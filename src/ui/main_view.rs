use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{
    App, Context, ExternalPaths, FocusHandle, Focusable, KeyBinding, MouseButton, SharedString,
    Window, actions, div, prelude::*, px, relative,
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
use crate::updater::{self, CURRENT_VERSION, CheckOutcome, UpdateInfo, UpdateProgress};
use crate::win32::{
    HwndHandle, TaskbarProgress, TaskbarState, extract_hwnd, flash_window_if_background,
    read_clipboard_files, reveal_in_explorer, set_window_title, write_clipboard_files,
};

actions!(slimvid, [PasteFiles, CopyOutput, CloseUpdateModal]);

pub fn register_key_bindings(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-v", PasteFiles, Some("SlimVidMain")),
        KeyBinding::new("ctrl-c", CopyOutput, Some("SlimVidMain")),
        KeyBinding::new("escape", CloseUpdateModal, Some("SlimVidMain")),
    ]);
}

#[derive(Debug, Clone)]
enum UpdateUiState {
    Idle,
    Checking,
    UpToDate,
    Available(UpdateInfo),
    Downloading { downloaded: u64, total: Option<u64> },
    Verifying,
    Installing,
    Error(String),
}

struct SimpleTooltip {
    text: SharedString,
    theme: Theme,
}

impl Render for SimpleTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        div()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .bg(t.card_elevated)
            .border_1()
            .border_color(t.border_hover)
            .shadow_md()
            .text_size(px(11.0))
            .text_color(t.text_primary)
            .child(self.text.clone())
    }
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
struct ActiveBatch {
    all_inputs: Vec<PathBuf>,
    pending: VecDeque<PathBuf>,
    completed_count: usize,
    output_paths: Vec<PathBuf>,
    total_original_size: u64,
    total_output_size: u64,
    total_elapsed_secs: f64,
    compressed_count: usize,
    overshoot_count: usize,
    failed_count: usize,
    preset: Preset,
}

impl ActiveBatch {
    fn new(mut inputs: Vec<PathBuf>, preset: Preset) -> Option<(Self, PathBuf)> {
        if inputs.is_empty() {
            return None;
        }
        let all_inputs = inputs.clone();
        let first = inputs.remove(0);
        let batch = Self {
            all_inputs,
            pending: VecDeque::from(inputs),
            completed_count: 0,
            output_paths: Vec::new(),
            total_original_size: 0,
            total_output_size: 0,
            total_elapsed_secs: 0.0,
            compressed_count: 0,
            overshoot_count: 0,
            failed_count: 0,
            preset,
        };
        Some((batch, first))
    }

    fn total(&self) -> usize {
        self.all_inputs.len()
    }

    fn current_index(&self) -> usize {
        (self.completed_count + 1).min(self.total())
    }

    fn enqueue(&mut self, more: Vec<PathBuf>) {
        self.all_inputs.extend(more.iter().cloned());
        self.pending.extend(more);
    }
}

enum BatchJobResult {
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
        input_path: PathBuf,
        output_path: PathBuf,
        used_preset: Preset,
        original_size: u64,
        output_size: u64,
        elapsed_secs: f64,
        copied: bool,
    },
    BatchDone {
        input_paths: Vec<PathBuf>,
        output_paths: Vec<PathBuf>,
        used_preset: Preset,
        total_original_size: u64,
        total_output_size: u64,
        total_elapsed_secs: f64,
        compressed_count: usize,
        overshoot_count: usize,
        failed_count: usize,
        copied: bool,
    },
    Overshoot {
        input_path: PathBuf,
        input_name: String,
        used_preset: Preset,
        original_size: u64,
        output_size: u64,
    },
    Error {
        input_path: PathBuf,
        message: String,
    },
}

pub struct MainView {
    focus_handle: FocusHandle,
    main_hwnd: Option<HwndHandle>,
    taskbar: Option<TaskbarProgress>,
    settings: AppSettings,
    ffmpeg: Option<FfmpegPaths>,
    encoder: Option<VideoEncoder>,
    detecting_gpu: bool,
    setup_state: SetupState,
    job_state: JobState,
    active_batch: Option<ActiveBatch>,
    pending_startup_paths: Vec<PathBuf>,
    is_dialog_open: bool,
    // Self-updater
    update_available: Option<UpdateInfo>,
    update_modal_open: bool,
    update_busy: bool,
    update_state: UpdateUiState,
}

impl Focusable for MainView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl MainView {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        settings: AppSettings,
        initial_paths: Vec<PathBuf>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let main_hwnd = extract_hwnd(window);
        let taskbar = TaskbarProgress::new();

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
            taskbar,
            settings,
            ffmpeg,
            encoder: cached_encoder,
            detecting_gpu: false,
            setup_state: SetupState::Idle { error: None },
            job_state: JobState::Ready { notice: None },
            active_batch: None,
            pending_startup_paths: Vec::new(),
            is_dialog_open: false,
            update_available: None,
            update_modal_open: false,
            update_busy: false,
            update_state: UpdateUiState::Idle,
        };

        if view.ffmpeg.is_none() || view.encoder.is_none() {
            view.pending_startup_paths = initial_paths;
            if view.ffmpeg.is_some() {
                view.trigger_gpu_detection(cx);
            }
        } else if !initial_paths.is_empty() {
            view.accept_input_paths(&initial_paths, cx);
        }

        if updater::should_auto_check(
            view.settings.auto_check_updates,
            view.settings.last_update_check_epoch,
            updater::current_epoch_secs(),
        ) {
            view.start_update_check(false, cx);
        }

        view
    }

    pub fn shutdown(&mut self) {
        self.active_batch = None;
        self.pending_startup_paths.clear();
        if let SetupState::Downloading { cancel, .. } = &self.setup_state {
            cancel.store(true, Ordering::Relaxed);
        }
        if let JobState::Running { control, .. } = &self.job_state {
            control.cancel_and_cleanup(Duration::from_secs(2));
        }
        if let (Some(hwnd), Some(tb)) = (self.main_hwnd, self.taskbar.as_ref()) {
            tb.set(hwnd, TaskbarState::None);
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

    fn is_update_in_progress(&self) -> bool {
        matches!(
            self.update_state,
            UpdateUiState::Downloading { .. }
                | UpdateUiState::Verifying
                | UpdateUiState::Installing
        )
    }

    fn is_modal_blocking(&self) -> bool {
        self.is_dialog_open || self.update_modal_open
    }

    fn open_update_modal(
        &mut self,
        trigger_check: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_dialog_open {
            return;
        }
        self.update_modal_open = true;
        if self.update_busy {
            if matches!(self.update_state, UpdateUiState::Idle) {
                self.update_state = UpdateUiState::Checking;
            }
        } else if trigger_check {
            self.start_update_check(true, cx);
        } else if let Some(info) = self.update_available.clone() {
            self.update_state = UpdateUiState::Available(info);
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn close_update_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_update_in_progress() {
            return;
        }
        self.update_modal_open = false;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn on_close_update_modal(
        &mut self,
        _: &CloseUpdateModal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.update_modal_open {
            self.close_update_modal(window, cx);
        }
    }

    fn toggle_auto_check_updates(&mut self, cx: &mut Context<Self>) {
        self.settings.auto_check_updates = !self.settings.auto_check_updates;
        save_settings(&self.settings);
        cx.notify();
    }

    fn open_update_fallback_page(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = updater::open_fallback_url() {
            self.update_state = UpdateUiState::Error(err);
            cx.notify();
        }
    }

    fn start_update_check(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.update_busy {
            return;
        }
        self.update_busy = true;
        if manual {
            self.update_state = UpdateUiState::Checking;
            cx.notify();
        }

        let (tx, rx) = async_channel::bounded::<Result<CheckOutcome, String>>(1);
        let spawn_res = std::thread::Builder::new()
            .name("slimvid-updater-check".into())
            .spawn(move || {
                let res = updater::check_latest_release();
                let _ = tx.send_blocking(res);
            });
        if let Err(err) = spawn_res {
            self.update_busy = false;
            if manual {
                self.update_state =
                    UpdateUiState::Error(format!("Failed to start update check thread: {err}"));
                cx.notify();
            }
            return;
        }

        cx.spawn(async move |this, cx| {
            let result = rx
                .recv()
                .await
                .unwrap_or_else(|_| Err("Update check was interrupted.".into()));
            let _ = this.update(cx, |view, cx| {
                view.update_busy = false;
                match result {
                    Ok(CheckOutcome::UpdateAvailable(info)) => {
                        view.settings.last_update_check_epoch = updater::current_epoch_secs();
                        save_settings(&view.settings);
                        view.update_available = Some(info.clone());
                        if manual || view.update_modal_open {
                            view.update_state = UpdateUiState::Available(info);
                        }
                        cx.notify();
                    }
                    Ok(CheckOutcome::UpToDate) => {
                        view.settings.last_update_check_epoch = updater::current_epoch_secs();
                        save_settings(&view.settings);
                        view.update_available = None;
                        if manual || view.update_modal_open {
                            view.update_state = UpdateUiState::UpToDate;
                        }
                        cx.notify();
                    }
                    Err(err) => {
                        if manual || view.update_modal_open {
                            view.update_state = UpdateUiState::Error(err);
                            cx.notify();
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn start_self_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.update_busy {
            return;
        }
        if self.is_busy() {
            self.update_state = UpdateUiState::Error(
                "Cannot update while compression or FFmpeg download is in progress. Please wait for it to finish or cancel it first."
                    .into(),
            );
            cx.notify();
            return;
        }
        let Some(info) = self.update_available.clone() else {
            return;
        };
        if !info.can_self_update() {
            self.update_state = UpdateUiState::Error(
                "This release does not include self-update assets or SHA256SUMS.txt. Please download it manually from the download page."
                    .into(),
            );
            cx.notify();
            return;
        }

        self.update_busy = true;
        self.update_state = UpdateUiState::Downloading {
            downloaded: 0,
            total: info.asset_size,
        };
        cx.notify();

        let (tx, rx) = async_channel::unbounded::<UpdateProgress>();
        let spawn_res = std::thread::Builder::new()
            .name("slimvid-updater-dl".into())
            .spawn(move || {
                let tx_prog = tx.clone();
                match updater::download_and_verify_update(&info, |p| {
                    let _ = tx_prog.send_blocking(p);
                }) {
                    Ok(verified) => {
                        let _ = tx.send_blocking(UpdateProgress::Ready(verified));
                    }
                    Err(err) => {
                        let _ = tx.send_blocking(UpdateProgress::Failed(err));
                    }
                }
            });
        if let Err(err) = spawn_res {
            self.update_busy = false;
            self.update_state =
                UpdateUiState::Error(format!("Failed to start update thread: {err}"));
            cx.notify();
            return;
        }

        cx.spawn_in(window, async move |this, cx| {
            let mut finished = false;
            while let Ok(progress) = rx.recv().await {
                match progress {
                    UpdateProgress::Downloading { downloaded, total } => {
                        let _ = this.update(cx, |view, cx| {
                            view.update_state = UpdateUiState::Downloading { downloaded, total };
                            cx.notify();
                        });
                    }
                    UpdateProgress::Verifying => {
                        let _ = this.update(cx, |view, cx| {
                            view.update_state = UpdateUiState::Verifying;
                            cx.notify();
                        });
                    }
                    UpdateProgress::Failed(err) => {
                        finished = true;
                        let _ = this.update(cx, |view, cx| {
                            view.update_busy = false;
                            view.update_state = UpdateUiState::Error(err);
                            cx.notify();
                        });
                        break;
                    }
                    UpdateProgress::Ready(verified) => {
                        finished = true;
                        let _ = this.update(cx, |view, cx| {
                            if view.is_busy() {
                                let _ = std::fs::remove_file(&verified.part_path);
                                view.update_busy = false;
                                view.update_state = UpdateUiState::Error(
                                    "Restart cancelled because a compression or download is in progress. Please try again once it completes."
                                        .into(),
                                );
                                cx.notify();
                                return;
                            }
                            view.update_state = UpdateUiState::Installing;
                            view.shutdown();
                            if let Err(err) = updater::swap_executable(
                                &verified.exe_path,
                                &verified.part_path,
                                &verified.old_path,
                            ) {
                                view.update_busy = false;
                                view.update_state = UpdateUiState::Error(err);
                                cx.notify();
                                return;
                            }
                            if let Err(err) = updater::launch_updated_executable(&verified.exe_path)
                            {
                                view.update_busy = false;
                                view.update_state = UpdateUiState::Error(err);
                                cx.notify();
                                return;
                            }
                            cx.quit();
                        });
                        break;
                    }
                }
            }
            if !finished {
                let _ = this.update(cx, |view, cx| {
                    view.update_busy = false;
                    view.update_state = UpdateUiState::Error(
                        "Update process was unexpectedly interrupted. Please download manually from the download page."
                            .into(),
                    );
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn is_cancelling(&self) -> bool {
        matches!(
            &self.job_state,
            JobState::Running { control, .. } if control.is_cancelled()
        )
    }

    fn sync_window_feedback(&self) {
        let Some(hwnd) = self.main_hwnd else {
            return;
        };

        let (tb_state, title) = match &self.job_state {
            JobState::Ready { .. } => (TaskbarState::None, "SlimVid".to_string()),
            JobState::Running { progress, .. } => {
                let batch_info = self
                    .active_batch
                    .as_ref()
                    .filter(|b| b.total() > 1)
                    .map(|b| (b.current_index(), b.total(), b.completed_count));

                match progress {
                    Some(snap) => {
                        let overall_frac = match batch_info {
                            Some((_, total, completed)) => {
                                ((completed as f64 + snap.fraction as f64) / total as f64)
                                    .clamp(0.0, 1.0)
                            }
                            None => f64::from(snap.fraction).clamp(0.0, 1.0),
                        };
                        let pct = (overall_frac * 100.0).round() as u32;
                        let title = match batch_info {
                            Some((idx, total, _)) => format!("SlimVid ({idx}/{total}) — {pct}%"),
                            None => format!("SlimVid — {pct}%"),
                        };
                        (
                            TaskbarState::Normal {
                                completed: (overall_frac * 1000.0).round() as u64,
                                total: 1000,
                            },
                            title,
                        )
                    }
                    None => {
                        let title = match batch_info {
                            Some((idx, total, _)) => format!("SlimVid ({idx}/{total}) — Working..."),
                            None => "SlimVid — Working...".to_string(),
                        };
                        (TaskbarState::Indeterminate, title)
                    }
                }
            }
            JobState::Done { .. } => (TaskbarState::None, "SlimVid — Done".to_string()),
            JobState::BatchDone {
                compressed_count,
                failed_count,
                ..
            } => {
                if *compressed_count > 0 {
                    (TaskbarState::None, "SlimVid — Done".to_string())
                } else if *failed_count > 0 {
                    (TaskbarState::Error, "SlimVid — Failed".to_string())
                } else {
                    (TaskbarState::Paused, "SlimVid — Original Kept".to_string())
                }
            }
            JobState::Overshoot { .. } => {
                (TaskbarState::Paused, "SlimVid — Original Kept".to_string())
            }
            JobState::Error { .. } => (TaskbarState::Error, "SlimVid — Failed".to_string()),
        };

        if let Some(tb) = self.taskbar.as_ref() {
            tb.set(hwnd, tb_state);
        }
        set_window_title(hwnd, &title);
    }

    fn notify_background_complete(&self) {
        if let Some(hwnd) = self.main_hwnd {
            flash_window_if_background(hwnd);
        }
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.settings.theme = self.settings.theme.toggle();
        save_settings(&self.settings);
        cx.notify();
    }

    fn select_preset(&mut self, preset: Preset, cx: &mut Context<Self>) {
        if matches!(self.job_state, JobState::Running { .. }) || self.is_modal_blocking() {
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
                if !view.pending_startup_paths.is_empty() && !view.is_busy() {
                    let pending = std::mem::take(&mut view.pending_startup_paths);
                    view.accept_input_paths(&pending, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_download_ffmpeg(&mut self, cx: &mut Context<Self>) {
        if matches!(self.setup_state, SetupState::Downloading { .. })
            || self.is_modal_blocking()
            || self.is_update_in_progress()
        {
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
        if self.is_modal_blocking()
            || self.is_update_in_progress()
            || matches!(self.setup_state, SetupState::Downloading { .. })
        {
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
        if self.is_modal_blocking()
            || self.is_update_in_progress()
            || self.is_busy()
            || self.ffmpeg.is_none()
        {
            return;
        }
        self.is_dialog_open = true;
        cx.notify();

        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title("Select video(s) to compress")
            .add_filter("Video files", SUPPORTED_VIDEO_EXTENSIONS);
        if let Some(hwnd) = self.main_hwnd.as_ref() {
            dialog = dialog.set_parent(hwnd);
        }

        cx.spawn(async move |this, cx| {
            let picked = dialog.pick_files().await.map(|handles| {
                handles
                    .into_iter()
                    .map(|h| h.path().to_path_buf())
                    .collect::<Vec<_>>()
            });
            let _ = this.update(cx, |view, cx| {
                view.is_dialog_open = false;
                if let Some(paths) = picked
                    && !paths.is_empty()
                {
                    view.accept_input_paths(&paths, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn on_paste_files(&mut self, _: &PasteFiles, _window: &mut Window, cx: &mut Context<Self>) {
        if self.ffmpeg.is_none()
            || matches!(self.setup_state, SetupState::Downloading { .. })
            || self.is_modal_blocking()
            || self.is_update_in_progress()
            || self.is_cancelling()
        {
            return;
        }
        let files = read_clipboard_files();
        if files.is_empty() {
            if !matches!(self.job_state, JobState::Running { .. }) {
                self.job_state = JobState::Ready {
                    notice: Some(
                        "No video file found on clipboard. Copy a video in Explorer first.".into(),
                    ),
                };
                self.sync_window_feedback();
                cx.notify();
            }
            return;
        }
        self.accept_input_paths(&files, cx);
    }

    fn on_copy_output(&mut self, _: &CopyOutput, _window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_blocking() {
            return;
        }
        self.copy_output_files(cx);
    }

    fn copy_output_files(&mut self, cx: &mut Context<Self>) {
        let hwnd = self.main_hwnd;
        match &mut self.job_state {
            JobState::Done {
                output_path,
                copied,
                ..
            } => {
                if write_clipboard_files(hwnd, std::slice::from_ref(output_path)) {
                    *copied = true;
                    cx.notify();
                }
            }
            JobState::BatchDone {
                output_paths,
                copied,
                ..
            } if !output_paths.is_empty() && write_clipboard_files(hwnd, output_paths) => {
                *copied = true;
                cx.notify();
            }
            _ => {}
        }
    }

    fn on_drop_paths(&mut self, paths: &ExternalPaths, _window: &mut Window, cx: &mut Context<Self>) {
        if self.ffmpeg.is_none()
            || matches!(self.setup_state, SetupState::Downloading { .. })
            || self.is_modal_blocking()
            || self.is_update_in_progress()
            || self.is_cancelling()
        {
            return;
        }
        self.accept_input_paths(paths.paths(), cx);
    }

    fn accept_input_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let valid: Vec<PathBuf> = paths
            .iter()
            .filter(|p| p.is_file() && is_supported_video_file(p))
            .cloned()
            .collect();

        if valid.is_empty() {
            if !matches!(self.job_state, JobState::Running { .. }) {
                self.job_state = JobState::Ready {
                    notice: Some(
                        "Please drop or paste a supported video file (MP4, MOV, MKV, WebM, AVI)."
                            .into(),
                    ),
                };
                self.sync_window_feedback();
                cx.notify();
            }
            return;
        }

        if matches!(self.job_state, JobState::Running { .. }) {
            if let Some(batch) = self.active_batch.as_mut() {
                batch.enqueue(valid);
                self.sync_window_feedback();
                cx.notify();
            }
            return;
        }

        self.start_batch(valid, cx);
    }

    fn start_batch(&mut self, inputs: Vec<PathBuf>, cx: &mut Context<Self>) {
        let preset = self.settings.preset;
        let Some((batch, first)) = ActiveBatch::new(inputs, preset) else {
            return;
        };
        self.active_batch = Some(batch);
        self.start_compress_job(first, preset, cx);
    }

    fn recompress_with_preset(&mut self, inputs: Vec<PathBuf>, preset: Preset, cx: &mut Context<Self>) {
        if self.is_busy()
            || self.is_modal_blocking()
            || self.is_update_in_progress()
            || self.ffmpeg.is_none()
        {
            return;
        }
        if self.settings.preset != preset {
            self.settings.preset = preset;
            save_settings(&self.settings);
        }
        self.start_batch(inputs, cx);
    }

    fn finish_job_and_advance(
        &mut self,
        input_path: PathBuf,
        input_name: String,
        preset: Preset,
        outcome: Result<BatchJobResult, String>,
        cx: &mut Context<Self>,
    ) {
        if self.is_cancelling() {
            self.active_batch = None;
            self.job_state = JobState::Ready {
                notice: Some("Compression cancelled.".into()),
            };
            self.sync_window_feedback();
            cx.notify();
            return;
        }

        let is_multi = self
            .active_batch
            .as_ref()
            .is_some_and(|b| b.total() > 1);

        if is_multi {
            if let Some(batch) = self.active_batch.as_mut() {
                batch.completed_count += 1;
                match outcome {
                    Ok(BatchJobResult::Done {
                        output_path,
                        original_size,
                        output_size,
                        elapsed_secs,
                    }) => {
                        batch.compressed_count += 1;
                        batch.total_original_size += original_size;
                        batch.total_output_size += output_size;
                        batch.total_elapsed_secs += elapsed_secs;
                        batch.output_paths.push(output_path);
                    }
                    Ok(BatchJobResult::Overshoot { original_size, .. }) => {
                        batch.overshoot_count += 1;
                        batch.total_original_size += original_size;
                        batch.total_output_size += original_size;
                    }
                    Err(_) => {
                        batch.failed_count += 1;
                    }
                }

                if let Some(next_input) = batch.pending.pop_front() {
                    let batch_preset = batch.preset;
                    self.start_compress_job(next_input, batch_preset, cx);
                    return;
                }
            }

            if let Some(batch) = self.active_batch.take() {
                self.job_state = JobState::BatchDone {
                    input_paths: batch.all_inputs,
                    output_paths: batch.output_paths,
                    used_preset: batch.preset,
                    total_original_size: batch.total_original_size,
                    total_output_size: batch.total_output_size,
                    total_elapsed_secs: batch.total_elapsed_secs,
                    compressed_count: batch.compressed_count,
                    overshoot_count: batch.overshoot_count,
                    failed_count: batch.failed_count,
                    copied: false,
                };
                self.sync_window_feedback();
                self.notify_background_complete();
                cx.notify();
            }
            return;
        }

        self.active_batch = None;
        self.job_state = match outcome {
            Ok(BatchJobResult::Done {
                output_path,
                original_size,
                output_size,
                elapsed_secs,
            }) => JobState::Done {
                input_path,
                output_path,
                used_preset: preset,
                original_size,
                output_size,
                elapsed_secs,
                copied: false,
            },
            Ok(BatchJobResult::Overshoot {
                original_size,
                output_size,
            }) => JobState::Overshoot {
                input_path,
                input_name,
                used_preset: preset,
                original_size,
                output_size,
            },
            Err(message) => JobState::Error {
                input_path,
                message,
            },
        };
        self.sync_window_feedback();
        self.notify_background_complete();
        cx.notify();
    }

    fn start_compress_job(&mut self, input: PathBuf, preset: Preset, cx: &mut Context<Self>) {
        let Some(paths) = self.ffmpeg.clone() else {
            return;
        };
        let encoder = self.encoder.unwrap_or(VideoEncoder::CpuX264);
        let input_name = file_name_display(&input);
        let control = CompressionControl::new();
        let rx = start_compression(paths, input.clone(), preset, encoder, Arc::clone(&control));

        self.job_state = JobState::Running {
            input_name: input_name.clone(),
            original_size: None,
            duration_secs: None,
            progress: None,
            preset,
            control,
        };
        self.sync_window_feedback();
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
                        view.sync_window_feedback();
                        cx.notify();
                    }
                    CompressEvent::Done {
                        output_path,
                        original_size,
                        output_size,
                        elapsed_secs,
                    } => {
                        done = true;
                        view.finish_job_and_advance(
                            input.clone(),
                            input_name.clone(),
                            preset,
                            Ok(BatchJobResult::Done {
                                output_path,
                                original_size,
                                output_size,
                                elapsed_secs,
                            }),
                            cx,
                        );
                    }
                    CompressEvent::Overshoot {
                        original_size,
                        output_size,
                    } => {
                        done = true;
                        view.finish_job_and_advance(
                            input.clone(),
                            input_name.clone(),
                            preset,
                            Ok(BatchJobResult::Overshoot {
                                original_size,
                                output_size,
                            }),
                            cx,
                        );
                    }
                    CompressEvent::Cancelled => {
                        done = true;
                        view.active_batch = None;
                        view.job_state = JobState::Ready {
                            notice: Some("Compression cancelled.".into()),
                        };
                        view.sync_window_feedback();
                        cx.notify();
                    }
                    CompressEvent::Failed(message) => {
                        done = true;
                        view.finish_job_and_advance(
                            input.clone(),
                            input_name.clone(),
                            preset,
                            Err(message),
                            cx,
                        );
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
                        view.finish_job_and_advance(
                            input.clone(),
                            input_name.clone(),
                            preset,
                            Err("Compression worker stopped unexpectedly.".into()),
                            cx,
                        );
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
        self.active_batch = None;
        self.job_state = JobState::Ready { notice: None };
        self.sync_window_feedback();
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
        let update_checking =
            self.update_busy && matches!(self.update_state, UpdateUiState::Checking);
        let available_version = self
            .update_available
            .as_ref()
            .map(|info| info.version.clone());
        let has_update = available_version.is_some();
        let update_tooltip: SharedString = match &available_version {
            Some(ver) => format!("Update available: v{ver}").into(),
            None if update_checking => "Checking for updates...".into(),
            None => "Check for updates".into(),
        };

        div()
            .h(px(46.0))
            .px_4()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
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
                            .flex_shrink_0()
                            .rounded(px(999.0))
                            .bg(t.accent),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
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
                            .id("btn-check-updates")
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .gap(px(5.0))
                            .px(if has_update { px(8.0) } else { px(7.0) })
                            .py_1()
                            .rounded(px(6.0))
                            .bg(if has_update { t.accent_soft } else { t.card_bg })
                            .border_1()
                            .border_color(if has_update { t.accent } else { t.border })
                            .text_xs()
                            .text_color(if has_update || update_checking {
                                t.accent
                            } else {
                                t.text_secondary
                            })
                            .cursor_pointer()
                            .hover(move |s| {
                                s.bg(if has_update {
                                    t.accent_soft
                                } else {
                                    t.card_hover
                                })
                                .border_color(if has_update {
                                    t.accent_hover
                                } else {
                                    t.border_hover
                                })
                            })
                            .tooltip(move |_window, cx| {
                                let text = update_tooltip.clone();
                                cx.new(move |_| SimpleTooltip { text, theme: t }).into()
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                let should_check = this.update_available.is_none();
                                this.open_update_modal(should_check, window, cx);
                            }))
                            .when(has_update, |el| {
                                el.child(
                                    div()
                                        .size(px(6.0))
                                        .flex_shrink_0()
                                        .rounded(px(999.0))
                                        .bg(t.accent),
                                )
                            })
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .line_height(px(14.0))
                                    .child("↻"),
                            )
                            .when_some(available_version, |el, ver| {
                                el.child(
                                    div()
                                        .text_size(px(11.0))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .child(format!("v{ver}")),
                                )
                            }),
                    )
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

    fn render_update_modal(&self, t: Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if !self.update_modal_open {
            return None;
        }
        let auto_on = self.settings.auto_check_updates;
        let in_progress = self.is_update_in_progress();
        let app_busy = self.is_busy();
        let state = self.update_state.clone();

        let body_section = match state {
            UpdateUiState::Available(info) => {
                let can_self_update = info.can_self_update();
                let install_enabled = can_self_update && !app_busy;
                let notes_preview = summarize_release_notes(&info.release_notes);
                let size_text = info
                    .asset_size
                    .map(|s| format!(" ({})", format_bytes(s)))
                    .unwrap_or_default();

                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .p(px(10.0))
                            .rounded(px(7.0))
                            .bg(t.accent_soft)
                            .border_1()
                            .border_color(t.accent)
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(t.text_primary)
                                    .child(format!("Update Available: v{}", info.version)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(t.text_secondary)
                                    .child(format!(
                                        "Current: v{CURRENT_VERSION}  →  Latest: v{}{size_text}",
                                        info.version
                                    )),
                            ),
                    )
                    .when_some(notes_preview, |el, notes| {
                        el.child(
                            div()
                                .p(px(8.0))
                                .rounded(px(6.0))
                                .bg(t.bg)
                                .border_1()
                                .border_color(t.border)
                                .text_size(px(11.0))
                                .line_height(px(16.0))
                                .text_color(t.text_secondary)
                                .child(notes),
                        )
                    })
                    .when(app_busy, |el| {
                        el.child(
                            div()
                                .px(px(8.0))
                                .py(px(6.0))
                                .rounded(px(5.0))
                                .bg(t.warning_bg)
                                .text_size(px(11.0))
                                .text_color(t.warning)
                                .child("Cannot update while compression or FFmpeg download is in progress. Wait for it to finish or cancel it first."),
                        )
                    })
                    .when(!app_busy && !can_self_update, |el| {
                        el.child(
                            div()
                                .px(px(8.0))
                                .py(px(6.0))
                                .rounded(px(5.0))
                                .bg(t.warning_bg)
                                .text_size(px(11.0))
                                .text_color(t.warning)
                                .child("This release is missing the auto-update binary or SHA256SUMS.txt. Please use the Download Page instead."),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("btn-update-later")
                                    .flex_shrink_0()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .bg(t.card_bg)
                                    .border_1()
                                    .border_color(t.border)
                                    .text_size(px(12.0))
                                    .text_color(t.text_secondary)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(t.card_hover).text_color(t.text_primary))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close_update_modal(window, cx);
                                    }))
                                    .child("Later"),
                            )
                            .child(
                                div()
                                    .id("btn-update-open-site")
                                    .flex_shrink_0()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .bg(t.card_bg)
                                    .border_1()
                                    .border_color(t.border)
                                    .text_size(px(12.0))
                                    .text_color(t.text_primary)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(t.card_hover).border_color(t.accent))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_update_fallback_page(cx);
                                    }))
                                    .child("Download Page"),
                            )
                            .child(
                                div()
                                    .id("btn-update-install")
                                    .flex_shrink_0()
                                    .px(px(12.0))
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .bg(if install_enabled {
                                        t.accent
                                    } else {
                                        t.card_elevated
                                    })
                                    .text_size(px(12.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(if install_enabled {
                                        t.accent_text
                                    } else {
                                        t.text_muted
                                    })
                                    .when(install_enabled, |el| {
                                        el.cursor_pointer()
                                            .hover(move |s| s.bg(t.accent_hover))
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if install_enabled {
                                            this.start_self_update(window, cx);
                                        }
                                    }))
                                    .child("Update & Restart"),
                            ),
                    )
                    .into_any_element()
            }
            UpdateUiState::Checking => div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .p(px(10.0))
                        .rounded(px(7.0))
                        .bg(t.card_bg)
                        .border_1()
                        .border_color(t.border)
                        .text_size(px(12.0))
                        .text_color(t.text_secondary)
                        .child("Checking GitHub Releases for the latest version..."),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("btn-update-checking-site")
                                .flex_shrink_0()
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .bg(t.card_bg)
                                .border_1()
                                .border_color(t.border)
                                .text_size(px(12.0))
                                .text_color(t.text_secondary)
                                .cursor_pointer()
                                .hover(move |s| s.bg(t.card_hover).text_color(t.text_primary))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_update_fallback_page(cx);
                                }))
                                .child("Download Page"),
                        )
                        .child(
                            div()
                                .id("btn-update-checking-close")
                                .flex_shrink_0()
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .bg(t.card_bg)
                                .border_1()
                                .border_color(t.border)
                                .text_size(px(12.0))
                                .text_color(t.text_secondary)
                                .cursor_pointer()
                                .hover(move |s| s.bg(t.card_hover).text_color(t.text_primary))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_update_modal(window, cx);
                                }))
                                .child("Close"),
                        ),
                )
                .into_any_element(),
            UpdateUiState::Downloading { downloaded, total } => {
                let ratio = total
                    .filter(|&tot| tot > 0)
                    .map(|tot| (downloaded as f32 / tot as f32).clamp(0.0, 1.0));
                let status_line = match total {
                    Some(tot) if tot > 0 => format!(
                        "Downloading... {} / {} ({:.0}%)",
                        format_bytes(downloaded),
                        format_bytes(tot),
                        ratio.unwrap_or(0.0) * 100.0
                    ),
                    _ => format!("Downloading... {}", format_bytes(downloaded)),
                };

                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .p(px(10.0))
                            .rounded(px(7.0))
                            .bg(t.card_bg)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(t.text_primary)
                                    .child(status_line),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(6.0))
                                    .rounded(px(999.0))
                                    .bg(t.track_bg)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(ratio.unwrap_or(0.25)))
                                            .rounded(px(999.0))
                                            .bg(t.accent),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(t.text_muted)
                                    .child("The download will be verified with SHA-256 before restarting automatically."),
                            ),
                    )
                    .into_any_element()
            }
            UpdateUiState::Verifying => div()
                .p(px(10.0))
                .rounded(px(7.0))
                .bg(t.card_bg)
                .border_1()
                .border_color(t.accent)
                .text_size(px(12.0))
                .text_color(t.text_primary)
                .child("Verifying SHA-256 checksum...")
                .into_any_element(),
            UpdateUiState::Installing => div()
                .p(px(10.0))
                .rounded(px(7.0))
                .bg(t.accent_soft)
                .border_1()
                .border_color(t.accent)
                .text_size(px(12.0))
                .text_color(t.text_primary)
                .child("Installing update and restarting...")
                .into_any_element(),
            UpdateUiState::Error(msg) => div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .p(px(10.0))
                        .rounded(px(7.0))
                        .bg(t.danger_bg)
                        .border_1()
                        .border_color(t.danger)
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(t.danger)
                                .child("Update Failed"),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .line_height(px(16.0))
                                .text_color(t.text_primary)
                                .child(msg),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("btn-update-err-later")
                                .flex_shrink_0()
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .bg(t.card_bg)
                                .border_1()
                                .border_color(t.border)
                                .text_size(px(12.0))
                                .text_color(t.text_secondary)
                                .cursor_pointer()
                                .hover(move |s| s.bg(t.card_hover).text_color(t.text_primary))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_update_modal(window, cx);
                                }))
                                .child("Later"),
                        )
                        .child(
                            div()
                                .id("btn-update-err-retry")
                                .flex_shrink_0()
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .bg(t.card_bg)
                                .border_1()
                                .border_color(t.border)
                                .text_size(px(12.0))
                                .text_color(t.text_primary)
                                .cursor_pointer()
                                .hover(move |s| s.bg(t.card_hover).border_color(t.accent))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.start_update_check(true, cx);
                                }))
                                .child("Retry"),
                        )
                        .child(
                            div()
                                .id("btn-update-err-site")
                                .flex_shrink_0()
                                .px(px(12.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .bg(t.accent)
                                .text_size(px(12.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(t.accent_text)
                                .cursor_pointer()
                                .hover(move |s| s.bg(t.accent_hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_update_fallback_page(cx);
                                }))
                                .child("Download Page"),
                        ),
                )
                .into_any_element(),
            UpdateUiState::UpToDate | UpdateUiState::Idle => {
                let is_up_to_date = matches!(self.update_state, UpdateUiState::UpToDate);
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .p(px(10.0))
                            .rounded(px(7.0))
                            .bg(if is_up_to_date { t.success_bg } else { t.card_bg })
                            .border_1()
                            .border_color(if is_up_to_date { t.success } else { t.border })
                            .text_size(px(12.0))
                            .text_color(if is_up_to_date {
                                t.success
                            } else {
                                t.text_secondary
                            })
                            .child(if is_up_to_date {
                                format!("You are up to date (v{CURRENT_VERSION}).")
                            } else {
                                "Check if a newer version of SlimVid is available.".to_string()
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("btn-update-idle-site")
                                    .flex_shrink_0()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .bg(t.card_bg)
                                    .border_1()
                                    .border_color(t.border)
                                    .text_size(px(12.0))
                                    .text_color(t.text_secondary)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(t.card_hover).text_color(t.text_primary))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_update_fallback_page(cx);
                                    }))
                                    .child("Download Page"),
                            )
                            .child(
                                div()
                                    .id("btn-update-recheck")
                                    .flex_shrink_0()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .bg(t.card_bg)
                                    .border_1()
                                    .border_color(t.border)
                                    .text_size(px(12.0))
                                    .text_color(t.text_primary)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(t.card_hover).border_color(t.accent))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_update_check(true, cx);
                                    }))
                                    .child("Check for Updates"),
                            )
                            .child(
                                div()
                                    .id("btn-update-idle-close")
                                    .flex_shrink_0()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .bg(t.accent)
                                    .text_size(px(12.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(t.accent_text)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(t.accent_hover))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close_update_modal(window, cx);
                                    }))
                                    .child("Close"),
                            ),
                    )
                    .into_any_element()
            }
        };

        Some(
            div()
                .id("update-modal-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .bg(t.overlay_bg)
                .flex()
                .items_center()
                .justify_center()
                .p(px(14.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.close_update_modal(window, cx);
                    }),
                )
                .child(
                    div()
                        .id("update-modal-card")
                        .w(px(420.0))
                        .max_w_full()
                        .p(px(16.0))
                        .flex()
                        .flex_col()
                        .gap(px(12.0))
                        .bg(t.bar_bg)
                        .border_1()
                        .border_color(t.border_hover)
                        .rounded(px(10.0))
                        .shadow_lg()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .text_size(px(14.0))
                                                .font_weight(gpui::FontWeight::BOLD)
                                                .text_color(t.text_primary)
                                                .child("Check for Updates"),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .px(px(6.0))
                                                .py(px(1.0))
                                                .rounded(px(4.0))
                                                .bg(t.card_bg)
                                                .border_1()
                                                .border_color(t.border)
                                                .text_size(px(10.5))
                                                .text_color(t.text_muted)
                                                .child(format!("v{CURRENT_VERSION}")),
                                        ),
                                )
                                .when(!in_progress, |el| {
                                    el.child(
                                        div()
                                            .id("btn-update-modal-close")
                                            .flex_shrink_0()
                                            .px(px(7.0))
                                            .py(px(2.0))
                                            .rounded(px(5.0))
                                            .text_size(px(11.0))
                                            .text_color(t.text_muted)
                                            .cursor_pointer()
                                            .hover(move |s| {
                                                s.bg(t.card_bg).text_color(t.text_primary)
                                            })
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.close_update_modal(window, cx);
                                            }))
                                            .child("Esc"),
                                    )
                                }),
                        )
                        .child(body_section)
                        .child(
                            div()
                                .pt(px(10.0))
                                .border_t_1()
                                .border_color(t.border)
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(t.text_secondary)
                                        .child("Check automatically on startup (daily)"),
                                )
                                .child(
                                    div()
                                        .id("btn-toggle-auto-update")
                                        .flex_shrink_0()
                                        .px(px(9.0))
                                        .py(px(3.0))
                                        .rounded(px(999.0))
                                        .border_1()
                                        .border_color(if auto_on { t.accent } else { t.border })
                                        .bg(if auto_on { t.accent_soft } else { t.card_bg })
                                        .text_size(px(11.0))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(if auto_on { t.accent } else { t.text_muted })
                                        .cursor_pointer()
                                        .hover(move |s| s.border_color(t.accent))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_auto_check_updates(cx);
                                        }))
                                        .child(if auto_on { "ON" } else { "OFF" }),
                                ),
                        ),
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

    fn render_copy_button(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        is_copied: bool,
        t: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let label: SharedString = if is_copied { "Copied!".into() } else { label.into() };
        div()
            .id(id)
            .px_4()
            .py_1p5()
            .rounded(px(8.0))
            .bg(if is_copied { t.success_bg } else { t.accent })
            .border_1()
            .border_color(if is_copied { t.success } else { t.accent })
            .text_xs()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(if is_copied { t.success } else { t.accent_text })
            .cursor_pointer()
            .hover(move |s| {
                if is_copied {
                    s.border_color(t.success)
                } else {
                    s.bg(t.accent_hover).border_color(t.accent_hover)
                }
            })
            .on_click(cx.listener(|this, _, _, cx| this.copy_output_files(cx)))
            .child(label)
    }

    fn render_main_stage(&self, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let selected_preset = self.settings.preset;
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
                        .child("Drop video(s) here"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(t.text_muted)
                        .child("Press Ctrl+V to paste copied file(s), or browse"),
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
                let batch_pill = self
                    .active_batch
                    .as_ref()
                    .filter(|b| b.total() > 1)
                    .map(|b| format!("{} / {}", b.current_index(), b.total()));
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
                    .drag_over::<ExternalPaths>(move |style, _, _, _| {
                        style.border_color(t.accent).bg(t.accent_soft)
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(t.text_primary)
                                            .child(truncate_chars(input_name, 42)),
                                    )
                                    .children(batch_pill.map(|label| {
                                        div()
                                            .flex_shrink_0()
                                            .px_2()
                                            .py_0p5()
                                            .rounded(px(999.0))
                                            .bg(t.accent_soft)
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(t.accent)
                                            .child(label)
                                    })),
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
                input_path,
                output_path,
                used_preset,
                original_size,
                output_size,
                elapsed_secs,
                copied,
            } => {
                let saved_pct = if *original_size > 0 {
                    (1.0 - (*output_size as f64 / *original_size as f64)) * 100.0
                } else {
                    0.0
                };
                let out_name = file_name_display(output_path);
                let reveal_path = output_path.clone();
                let recompress_input = input_path.clone();
                let preset_changed = selected_preset != *used_preset;
                let is_copied = *copied;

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
                            .child(self.render_copy_button("btn-copy-file", "Copy File", is_copied, t, cx))
                            .child(
                                div()
                                    .id("btn-show-folder")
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
                                    .on_click(move |_, _, _| reveal_in_explorer(&reveal_path))
                                    .child("Show in Folder"),
                            )
                            .child(if preset_changed {
                                div()
                                    .id("btn-recompress")
                                    .px_3()
                                    .py_1p5()
                                    .rounded(px(8.0))
                                    .bg(t.accent_soft)
                                    .border_1()
                                    .border_color(t.accent)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(t.accent)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(t.card_hover))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.recompress_with_preset(
                                            vec![recompress_input.clone()],
                                            selected_preset,
                                            cx,
                                        );
                                    }))
                                    .child(format!("Re-run {}", selected_preset.label()))
                            } else {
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
                                    .child("Another")
                            }),
                    )
            }
            JobState::BatchDone {
                input_paths,
                output_paths,
                used_preset,
                total_original_size,
                total_output_size,
                total_elapsed_secs,
                compressed_count,
                overshoot_count,
                failed_count,
                copied,
            } => {
                let saved_pct = if *total_original_size > 0 {
                    (1.0 - (*total_output_size as f64 / *total_original_size as f64)) * 100.0
                } else {
                    0.0
                };
                let has_outputs = !output_paths.is_empty();
                let first_output = output_paths.first().cloned();
                let recompress_inputs = input_paths.clone();
                let preset_changed = selected_preset != *used_preset;
                let is_copied = *copied;

                let (badge_text, badge_fg, badge_bg, card_border) = if *compressed_count > 0 {
                    let unit = if *compressed_count == 1 { "file" } else { "files" };
                    (
                        format!(
                            "Saved {:.1}% · {} {unit} in {:.1}s",
                            saved_pct, compressed_count, total_elapsed_secs
                        ),
                        t.success,
                        t.success_bg,
                        t.success,
                    )
                } else if *failed_count > 0 {
                    (
                        format!("Batch finished with {} failure(s)", failed_count),
                        t.danger,
                        t.danger_bg,
                        t.danger,
                    )
                } else {
                    (
                        "All files already compact".into(),
                        t.warning,
                        t.warning_bg,
                        t.warning,
                    )
                };

                let mut summary_parts = vec![format!(
                    "{}  ->  {}",
                    format_bytes(*total_original_size),
                    format_bytes(*total_output_size)
                )];
                if *overshoot_count > 0 {
                    summary_parts.push(format!("{} kept", overshoot_count));
                }
                if *failed_count > 0 {
                    summary_parts.push(format!("{} failed", failed_count));
                }
                let summary_line = summary_parts.join("   ·   ");

                div()
                    .flex_1()
                    .rounded(px(12.0))
                    .bg(t.card_bg)
                    .border_1()
                    .border_color(card_border)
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
                            .bg(badge_bg)
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(badge_fg)
                            .child(badge_text),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(t.text_primary)
                            .child(format!("{} videos processed", input_paths.len())),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(t.text_secondary)
                            .child(summary_line),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .mt_1()
                            .children(has_outputs.then(|| {
                                let label = if output_paths.len() == 1 {
                                    "Copy File".to_string()
                                } else {
                                    format!("Copy {} Files", output_paths.len())
                                };
                                self.render_copy_button("btn-copy-batch", label, is_copied, t, cx)
                            }))
                            .children(first_output.map(|reveal_path| {
                                div()
                                    .id("btn-batch-folder")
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
                                    .on_click(move |_, _, _| reveal_in_explorer(&reveal_path))
                                    .child("Show Folder")
                            }))
                            .child(if preset_changed {
                                div()
                                    .id("btn-batch-recompress")
                                    .px_3()
                                    .py_1p5()
                                    .rounded(px(8.0))
                                    .bg(t.accent_soft)
                                    .border_1()
                                    .border_color(t.accent)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(t.accent)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(t.card_hover))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.recompress_with_preset(
                                            recompress_inputs.clone(),
                                            selected_preset,
                                            cx,
                                        );
                                    }))
                                    .child(format!("Re-run {}", selected_preset.label()))
                            } else {
                                div()
                                    .id("btn-batch-another")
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
                                    .child("Another")
                            }),
                    )
            }
            JobState::Overshoot {
                input_path,
                input_name,
                used_preset,
                original_size,
                output_size,
            } => {
                let recompress_input = input_path.clone();
                let alt_preset = if selected_preset != *used_preset {
                    Some(selected_preset)
                } else if *used_preset == Preset::Balanced {
                    Some(Preset::Under10MB)
                } else {
                    None
                };

                div()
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
                            .flex()
                            .items_center()
                            .gap_2()
                            .children(alt_preset.map(|target| {
                                div()
                                    .id("btn-overshoot-retry")
                                    .px_4()
                                    .py_1p5()
                                    .rounded(px(8.0))
                                    .bg(t.accent)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(t.accent_text)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(t.accent_hover))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.recompress_with_preset(
                                            vec![recompress_input.clone()],
                                            target,
                                            cx,
                                        );
                                    }))
                                    .child(format!("Try {}", target.label()))
                            }))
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
                    )
            }
            JobState::Error {
                input_path,
                message,
            } => {
                let retry_input = input_path.clone();

                div()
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
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("btn-error-retry")
                                    .px_4()
                                    .py_1p5()
                                    .rounded(px(8.0))
                                    .bg(t.accent)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(t.accent_text)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(t.accent_hover))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.recompress_with_preset(
                                            vec![retry_input.clone()],
                                            selected_preset,
                                            cx,
                                        );
                                    }))
                                    .child("Retry"),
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
                    )
            }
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
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                window.focus(&this.focus_handle, cx);
            }))
            .on_action(cx.listener(Self::on_paste_files))
            .on_action(cx.listener(Self::on_copy_output))
            .on_action(cx.listener(Self::on_close_update_modal))
            .on_drop(cx.listener(Self::on_drop_paths))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.text_primary)
            .child(self.render_top_bar(t, cx))
            .child(body)
            .children(self.render_update_modal(t, cx))
    }
}

fn summarize_release_notes(notes: &str) -> Option<String> {
    let lines: Vec<&str> = notes
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(4)
        .collect();
    if lines.is_empty() {
        return None;
    }
    let joined = lines.join("\n");
    let mut chars = joined.chars();
    let prefix: String = chars.by_ref().take(220).collect();
    if chars.next().is_some() {
        Some(format!("{prefix}…"))
    } else {
        Some(prefix)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_batch_tracks_queue_and_enqueue() {
        assert!(ActiveBatch::new(Vec::new(), Preset::Balanced).is_none());

        let (mut batch, first) = ActiveBatch::new(
            vec![PathBuf::from("a.mp4"), PathBuf::from("b.mp4")],
            Preset::Under10MB,
        )
        .unwrap();
        assert_eq!(first, PathBuf::from("a.mp4"));
        assert_eq!(batch.total(), 2);
        assert_eq!(batch.current_index(), 1);

        batch.enqueue(vec![PathBuf::from("c.mp4")]);
        assert_eq!(batch.total(), 3);
        assert_eq!(batch.pending.pop_front(), Some(PathBuf::from("b.mp4")));
        batch.completed_count += 1;
        assert_eq!(batch.current_index(), 2);
        assert_eq!(batch.pending.pop_front(), Some(PathBuf::from("c.mp4")));
        assert!(batch.pending.is_empty());
    }
}
