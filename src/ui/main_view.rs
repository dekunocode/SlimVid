use std::cell::Cell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{
    App, Bounds, Context, CursorStyle, Entity, ExternalPaths, FocusHandle, Focusable, Image,
    ImageFormat, KeyBinding, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    SharedString, Subscription, Window, actions, canvas, div, prelude::*, px, relative,
};

use crate::core::compress::{
    CompressEvent, CompressionControl, EncodePlan, Preset, ProgressSnapshot,
    SUPPORTED_VIDEO_EXTENSIONS, compute_encode_plan, is_supported_video_file,
    sanitize_custom_target_mb, start_compression,
};
use crate::core::ffmpeg_locator::{
    DownloadEvent, DownloadPhase, FFMPEG_SOURCE_LABEL, FfmpegPaths, locate_ffmpeg, locate_in_dir,
    managed_bin_dir, start_ffmpeg_download,
};
use crate::core::gpu::{VideoEncoder, detect_best_encoder_async};
use crate::core::preview::{
    TrialPreviewResult, extract_frame_png_async, run_trial_preview_async,
};
use crate::core::probe::{MediaInfo, probe_media};
use crate::core::sample_video::generate_sample_video_async;
use crate::core::trim_detect::{TrimRange, TrimSuggestion, detect_trim_suggestion_async};
use crate::core::{format_bytes, format_duration};
use crate::i18n::Localizer;
use crate::sendto;
use crate::settings::{AppSettings, save_settings};
use crate::ui::command_palette::{
    CommandPaletteState, PaletteItem, PaletteLabels, PaletteSelectNext, PaletteSelectPrev,
    filter_items, keycap, render_command_palette,
};
use crate::ui::split_preview::{SplitPreviewState, render_split_preview};
use crate::ui::text_input::{TextInput, TextInputEvent};
use crate::ui::theme::{Theme, ThemeMode};
#[cfg(not(feature = "offline"))]
use crate::updater::{self, CURRENT_VERSION, CheckOutcome, UpdateInfo, UpdateProgress};
#[cfg(feature = "offline")]
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
use crate::win32::{
    HwndHandle, TaskbarProgress, TaskbarState, extract_hwnd, flash_window_if_background,
    read_clipboard_files, reveal_in_explorer, set_window_title, write_clipboard_files,
};

actions!(
    slimvid,
    [
        PasteFiles,
        CopyOutput,
        OpenVideoDialog,
        ToggleCommandPalette,
        StartCompressAction,
        CloseOverlay,
    ]
);

pub fn register_key_bindings(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-v", PasteFiles, Some("SlimVidMain")),
        KeyBinding::new("ctrl-c", CopyOutput, Some("SlimVidMain")),
        KeyBinding::new("ctrl-o", OpenVideoDialog, Some("SlimVidMain")),
        KeyBinding::new("f5", StartCompressAction, Some("SlimVidMain")),
        KeyBinding::new("escape", CloseOverlay, Some("SlimVidMain")),
        // Global inside the window so Ctrl+K works even when a text input has focus.
        KeyBinding::new("ctrl-k", ToggleCommandPalette, None),
    ]);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToastKind {
    Info,
    Success,
    Error,
}

#[derive(Debug, Clone)]
struct ToastMessage {
    text: String,
    kind: ToastKind,
    seq: u64,
}

#[derive(Debug, Clone)]
enum PaletteAction {
    OpenVideo,
    TrySampleVideo,
    SelectPreset(Preset),
    RunTrialPreview,
    DetectAutoTrim,
    ToggleApplyAutoTrim,
    StartCompression,
    ToggleTheme,
    CycleLanguage,
    ToggleSendTo,
    #[cfg(not(feature = "offline"))]
    CheckUpdates,
    ResetToReady,
}

#[cfg(not(feature = "offline"))]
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
    custom_target_mb: f64,
}

impl ActiveBatch {
    fn new(
        mut inputs: Vec<PathBuf>,
        preset: Preset,
        custom_target_mb: f64,
    ) -> Option<(Self, PathBuf)> {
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
            custom_target_mb,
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
        trimmed: bool,
    },
    Overshoot {
        original_size: u64,
        output_size: u64,
    },
}

struct TrialPreviewView {
    before_img: Arc<Image>,
    after_img: Arc<Image>,
    trial_start_secs: f64,
    trial_bytes: u64,
    estimated_final_bytes: u64,
    reduction_pct: f64,
    trial_duration_secs: f64,
    elapsed_ms: u64,
    stale: bool,
}

#[derive(Debug, Clone)]
enum TrimDetectState {
    Idle,
    Scanning,
    Suggested(TrimSuggestion),
    NoneFound,
    Error(String),
}

struct LoadedWorkspace {
    input_path: PathBuf,
    queued_extra: Vec<PathBuf>,
    info: MediaInfo,
    trim: TrimRange,
    playhead_secs: f64,
    trim_detect: TrimDetectState,
    auto_trim_applied: bool,
    source_frame: Option<Arc<Image>>,
    trial_running: bool,
    trial_error: Option<String>,
    trial_preview: Option<TrialPreviewView>,
    split_state: SplitPreviewState,
    timeline_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    timeline_dragging: bool,
    gen_id: u64,
}

impl LoadedWorkspace {
    fn all_inputs(&self) -> Vec<PathBuf> {
        let mut all = Vec::with_capacity(1 + self.queued_extra.len());
        all.push(self.input_path.clone());
        all.extend(self.queued_extra.iter().cloned());
        all
    }

    fn aspect_size(&self) -> (u32, u32) {
        (
            self.info.width.unwrap_or(1280).max(1),
            self.info.height.unwrap_or(720).max(1),
        )
    }

    fn release_images(&mut self, cx: &mut App) {
        if let Some(img) = self.source_frame.take() {
            img.remove_asset(cx);
        }
        if let Some(trial) = self.trial_preview.take() {
            trial.before_img.remove_asset(cx);
            trial.after_img.remove_asset(cx);
        }
    }
}

enum JobState {
    Ready {
        notice: Option<String>,
    },
    Loaded(Box<LoadedWorkspace>),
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
        trimmed: bool,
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
    generating_sample: bool,
    probing_load: bool,
    workspace_gen: u64,
    // UX Kit: SendTo, Command Palette, Toast, Custom MB input
    sendto_registered: bool,
    palette: CommandPaletteState,
    custom_mb_input: Entity<TextInput>,
    toast: Option<ToastMessage>,
    toast_seq: u64,
    _subscriptions: Vec<Subscription>,
    // Self-updater
    #[cfg(not(feature = "offline"))]
    update_available: Option<UpdateInfo>,
    #[cfg(not(feature = "offline"))]
    update_modal_open: bool,
    #[cfg(not(feature = "offline"))]
    update_busy: bool,
    #[cfg(not(feature = "offline"))]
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
        let theme = settings.theme.to_theme();
        let loc = Localizer::new(settings.language);

        let palette = CommandPaletteState::new(loc.get("palette.placeholder"), theme, cx);
        let initial_mb_str = format_mb_input(settings.custom_target_mb);
        let custom_mb_input = cx.new(|cx| {
            TextInput::new(
                "custom-mb-input",
                "8.0",
                initial_mb_str,
                26.0,
                theme,
                cx,
            )
        });

        let pal_sub = cx.subscribe_in(
            &palette.input,
            window,
            |this, _, event: &TextInputEvent, window, cx| match event {
                TextInputEvent::Changed => {
                    this.palette.selected_index = 0;
                    this.palette.scroll_handle.scroll_to_item(0);
                    cx.notify();
                }
                TextInputEvent::Submit => {
                    this.execute_selected_palette_item(window, cx);
                }
                TextInputEvent::Escape => {
                    this.close_command_palette(window, cx);
                }
            },
        );

        let mb_sub = cx.subscribe_in(
            &custom_mb_input,
            window,
            |this, _, event: &TextInputEvent, window, cx| match event {
                TextInputEvent::Changed => {
                    this.apply_custom_mb_from_input(false, cx);
                }
                TextInputEvent::Submit => {
                    this.apply_custom_mb_from_input(true, cx);
                    window.focus(&this.focus_handle, cx);
                }
                TextInputEvent::Escape => {
                    window.focus(&this.focus_handle, cx);
                }
            },
        );

        let ffmpeg = locate_ffmpeg(settings.custom_ffmpeg_dir.as_deref());
        let cached_encoder = ffmpeg.as_ref().and_then(|paths| {
            let current = paths.ffmpeg.to_string_lossy();
            if settings.cached_ffmpeg_path.as_deref() == Some(current.as_ref()) {
                settings.cached_encoder
            } else {
                None
            }
        });

        let sendto_registered = sendto::is_registered();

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
            generating_sample: false,
            probing_load: false,
            workspace_gen: 0,
            sendto_registered,
            palette,
            custom_mb_input,
            toast: None,
            toast_seq: 0,
            _subscriptions: vec![pal_sub, mb_sub],
            #[cfg(not(feature = "offline"))]
            update_available: None,
            #[cfg(not(feature = "offline"))]
            update_modal_open: false,
            #[cfg(not(feature = "offline"))]
            update_busy: false,
            #[cfg(not(feature = "offline"))]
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

        #[cfg(not(feature = "offline"))]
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

    fn loc(&self) -> Localizer {
        Localizer::new(self.settings.language)
    }

    fn preset_label(&self, preset: Preset) -> String {
        self.loc().get(preset.label_key()).to_string()
    }

    fn preset_subtitle(&self, preset: Preset) -> String {
        let loc = self.loc();
        if preset == Preset::CustomMB {
            loc.format1(
                preset.subtitle_key(),
                &format_mb_input(self.settings.custom_target_mb),
            )
        } else {
            loc.get(preset.subtitle_key()).to_string()
        }
    }

    fn is_busy(&self) -> bool {
        matches!(self.job_state, JobState::Running { .. })
            || matches!(self.setup_state, SetupState::Downloading { .. })
            || self.generating_sample
    }

    fn is_update_in_progress(&self) -> bool {
        #[cfg(not(feature = "offline"))]
        {
            matches!(
                self.update_state,
                UpdateUiState::Downloading { .. }
                    | UpdateUiState::Verifying
                    | UpdateUiState::Installing
            )
        }
        #[cfg(feature = "offline")]
        {
            false
        }
    }

    fn is_modal_blocking(&self) -> bool {
        #[cfg(not(feature = "offline"))]
        {
            self.is_dialog_open || self.update_modal_open || self.palette.open
        }
        #[cfg(feature = "offline")]
        {
            self.is_dialog_open || self.palette.open
        }
    }

    fn show_toast(&mut self, text: impl Into<String>, kind: ToastKind, cx: &mut Context<Self>) {
        self.toast_seq = self.toast_seq.wrapping_add(1);
        let seq = self.toast_seq;
        self.toast = Some(ToastMessage {
            text: text.into(),
            kind,
            seq,
        });
        cx.notify();

        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(4)).await;
            let _ = this.update(cx, |view, cx| {
                if view.toast.as_ref().is_some_and(|t| t.seq == seq) {
                    view.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn dismiss_toast(&mut self, cx: &mut Context<Self>) {
        self.toast = None;
        cx.notify();
    }

    fn toggle_sendto(&mut self, cx: &mut Context<Self>) {
        let loc = self.loc();
        if self.sendto_registered {
            match sendto::unregister() {
                Ok(_) => {
                    self.sendto_registered = false;
                    self.show_toast(loc.get("sendto.toast_unregistered"), ToastKind::Info, cx);
                }
                Err(err) => {
                    self.show_toast(
                        loc.format1("sendto.toast_failed", &err),
                        ToastKind::Error,
                        cx,
                    );
                }
            }
        } else {
            match sendto::register() {
                Ok(_) => {
                    self.sendto_registered = true;
                    self.show_toast(loc.get("sendto.toast_registered"), ToastKind::Success, cx);
                }
                Err(err) => {
                    self.show_toast(
                        loc.format1("sendto.toast_failed", &err),
                        ToastKind::Error,
                        cx,
                    );
                }
            }
        }
    }

    fn cycle_language(&mut self, cx: &mut Context<Self>) {
        self.settings.language = self.settings.language.cycle_next();
        save_settings(&self.settings);
        let placeholder = self.loc().get("palette.placeholder");
        self.palette.set_placeholder(placeholder, cx);
        cx.notify();
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.settings.theme = self.settings.theme.toggle();
        save_settings(&self.settings);
        let t = self.theme();
        self.palette.set_theme(t, cx);
        self.custom_mb_input.update(cx, |inp, cx| inp.set_theme(t, cx));
        cx.notify();
    }

    fn apply_custom_mb_from_input(&mut self, normalize_text: bool, cx: &mut Context<Self>) {
        let raw = self.custom_mb_input.read(cx).text().trim().to_string();
        if let Ok(parsed) = raw.parse::<f64>()
            && parsed.is_finite()
            && parsed > 0.0
        {
            let sanitized = sanitize_custom_target_mb(parsed);
            if (self.settings.custom_target_mb - sanitized).abs() > 1e-4 {
                self.settings.custom_target_mb = sanitized;
                save_settings(&self.settings);
                self.mark_trial_stale();
            }
            if normalize_text {
                let formatted = format_mb_input(sanitized);
                self.custom_mb_input
                    .update(cx, |inp, cx| inp.set_text_silent(formatted, cx));
            }
            cx.notify();
        } else if normalize_text {
            let formatted = format_mb_input(self.settings.custom_target_mb);
            self.custom_mb_input
                .update(cx, |inp, cx| inp.set_text_silent(formatted, cx));
            cx.notify();
        }
    }

    fn nudge_custom_mb(&mut self, delta: f64, cx: &mut Context<Self>) {
        let next = sanitize_custom_target_mb(self.settings.custom_target_mb + delta);
        self.settings.custom_target_mb = (next * 2.0).round() / 2.0;
        save_settings(&self.settings);
        let formatted = format_mb_input(self.settings.custom_target_mb);
        self.custom_mb_input
            .update(cx, |inp, cx| inp.set_text_silent(formatted, cx));
        self.mark_trial_stale();
        cx.notify();
    }

    fn mark_trial_stale(&mut self) {
        if let JobState::Loaded(ws) = &mut self.job_state
            && let Some(trial) = ws.trial_preview.as_mut()
        {
            trial.stale = true;
        }
    }

    fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(not(feature = "offline"))]
        if self.is_dialog_open || self.update_modal_open {
            return;
        }
        #[cfg(feature = "offline")]
        if self.is_dialog_open {
            return;
        }
        self.palette.open(window, cx);
        cx.notify();
    }

    fn close_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.palette.open {
            return;
        }
        self.palette.close(&self.focus_handle, window, cx);
        cx.notify();
    }

    fn on_toggle_command_palette(
        &mut self,
        _: &ToggleCommandPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.palette.open {
            self.close_command_palette(window, cx);
        } else {
            self.open_command_palette(window, cx);
        }
    }

    fn on_open_video_dialog(
        &mut self,
        _: &OpenVideoDialog,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.browse_video_file(cx);
    }

    fn on_start_compress_action(
        &mut self,
        _: &StartCompressAction,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_modal_blocking() {
            self.start_compress_from_loaded(cx);
        }
    }

    fn on_close_overlay(
        &mut self,
        _: &CloseOverlay,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.palette.open {
            self.close_command_palette(window, cx);
        } else {
            #[cfg(not(feature = "offline"))]
            if self.update_modal_open {
                self.close_update_modal(window, cx);
            }
        }
    }

    fn build_palette_items(&self) -> Vec<PaletteItem<PaletteAction>> {
        let loc = self.loc();
        let has_ffmpeg = self.ffmpeg.is_some();
        let can_operate = has_ffmpeg && !self.is_busy();
        let is_loaded = matches!(self.job_state, JobState::Loaded(_));
        let has_trim_suggestion = matches!(
            &self.job_state,
            JobState::Loaded(ws) if matches!(ws.trim_detect, TrimDetectState::Suggested(_)) || ws.auto_trim_applied
        );

        vec![
            PaletteItem {
                action: PaletteAction::OpenVideo,
                title: loc.get("palette.cmd.open").into(),
                subtitle: Some(loc.get("palette.cmd.open_sub").into()),
                shortcut: Some("Ctrl+O"),
                keywords: "open browse video file 動画 開く 選択 打开".into(),
                enabled: can_operate,
            },
            PaletteItem {
                action: PaletteAction::TrySampleVideo,
                title: loc.get("palette.cmd.sample").into(),
                subtitle: Some(loc.get("palette.cmd.sample_sub").into()),
                shortcut: None,
                keywords: "sample demo try test video サンプル 試す 示例".into(),
                enabled: can_operate,
            },
            PaletteItem {
                action: PaletteAction::StartCompression,
                title: loc.get("palette.cmd.compress").into(),
                subtitle: None,
                shortcut: Some("F5"),
                keywords: "compress encode run start 圧縮 開始 実行 压缩".into(),
                enabled: can_operate && is_loaded,
            },
            PaletteItem {
                action: PaletteAction::RunTrialPreview,
                title: loc.get("palette.cmd.trial_preview").into(),
                subtitle: None,
                shortcut: None,
                keywords: "3s preview live trial split compare 3秒 試し圧縮 比較 试压 对比".into(),
                enabled: can_operate && is_loaded,
            },
            PaletteItem {
                action: PaletteAction::DetectAutoTrim,
                title: loc.get("palette.cmd.detect_trim").into(),
                subtitle: None,
                shortcut: None,
                keywords: "trim auto detect still silence freeze 冒頭 末尾 静止 無音 トリム 検出 裁剪"
                    .into(),
                enabled: can_operate && is_loaded,
            },
            PaletteItem {
                action: PaletteAction::ToggleApplyAutoTrim,
                title: loc.get("palette.cmd.apply_trim").into(),
                subtitle: None,
                shortcut: None,
                keywords: "apply reset trim cut 適用 解除 トリム カット".into(),
                enabled: can_operate && has_trim_suggestion,
            },
            PaletteItem {
                action: PaletteAction::SelectPreset(Preset::Discord10MB),
                title: loc.get("palette.cmd.preset_discord").into(),
                subtitle: None,
                shortcut: None,
                keywords: "preset discord 10mb 9.5mb target プリセット 目標容量".into(),
                enabled: !matches!(self.job_state, JobState::Running { .. }),
            },
            PaletteItem {
                action: PaletteAction::SelectPreset(Preset::Blog2MB),
                title: loc.get("palette.cmd.preset_blog").into(),
                subtitle: None,
                shortcut: None,
                keywords: "preset blog 2mb 1.9mb 720p web ブログ プリセット".into(),
                enabled: !matches!(self.job_state, JobState::Running { .. }),
            },
            PaletteItem {
                action: PaletteAction::SelectPreset(Preset::XSns15MB),
                title: loc.get("palette.cmd.preset_xsns").into(),
                subtitle: None,
                shortcut: None,
                keywords: "preset x twitter sns 15mb social プリセット".into(),
                enabled: !matches!(self.job_state, JobState::Running { .. }),
            },
            PaletteItem {
                action: PaletteAction::SelectPreset(Preset::CustomMB),
                title: loc.get("palette.cmd.preset_custom").into(),
                subtitle: None,
                shortcut: None,
                keywords: "preset custom mb target size bitrate カスタム 目標容量 ビットレート".into(),
                enabled: !matches!(self.job_state, JobState::Running { .. }),
            },
            PaletteItem {
                action: PaletteAction::SelectPreset(Preset::Balanced),
                title: loc.get("palette.cmd.preset_balanced").into(),
                subtitle: None,
                shortcut: None,
                keywords: "preset balanced quality crf バランス 高画質".into(),
                enabled: !matches!(self.job_state, JobState::Running { .. }),
            },
            PaletteItem {
                action: PaletteAction::ToggleTheme,
                title: loc.get("palette.cmd.theme").into(),
                subtitle: None,
                shortcut: None,
                keywords: "theme dark light appearance テーマ ダーク ライト 深色 浅色".into(),
                enabled: true,
            },
            PaletteItem {
                action: PaletteAction::CycleLanguage,
                title: loc.get("palette.cmd.lang").into(),
                subtitle: Some(self.loc().lang().native_name().into()),
                shortcut: None,
                keywords: "language locale ja en zh 日本語 英語 言語 中文 语言".into(),
                enabled: true,
            },
            PaletteItem {
                action: PaletteAction::ToggleSendTo,
                title: loc
                    .get(if self.sendto_registered {
                        "palette.cmd.sendto_unreg"
                    } else {
                        "palette.cmd.sendto_reg"
                    })
                    .into(),
                subtitle: None,
                shortcut: None,
                keywords: "sendto explorer shell right click shortcut 送る 登録 解除 发送到".into(),
                enabled: true,
            },
            #[cfg(not(feature = "offline"))]
            PaletteItem {
                action: PaletteAction::CheckUpdates,
                title: loc.get("palette.cmd.update").into(),
                subtitle: None,
                shortcut: None,
                keywords: "update version release check 更新 アップデート 检查更新".into(),
                enabled: true,
            },
            PaletteItem {
                action: PaletteAction::ResetToReady,
                title: loc.get("palette.cmd.reset").into(),
                subtitle: None,
                shortcut: None,
                keywords: "clear reset close back 戻る クリア 初期".into(),
                enabled: !matches!(self.job_state, JobState::Ready { .. } | JobState::Running { .. }),
            },
        ]
    }

    fn execute_selected_palette_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.build_palette_items();
        let filtered = filter_items(&items, self.palette.query(cx));
        if filtered.is_empty() {
            return;
        }
        let pos = self.palette.selected_index.min(filtered.len() - 1);
        let item = &items[filtered[pos]];
        if !item.enabled {
            return;
        }
        let action = item.action.clone();
        self.execute_palette_action(action, window, cx);
    }

    fn execute_palette_action(
        &mut self,
        action: PaletteAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_command_palette(window, cx);
        match action {
            PaletteAction::OpenVideo => self.browse_video_file(cx),
            PaletteAction::TrySampleVideo => self.start_generate_sample_video(cx),
            PaletteAction::SelectPreset(preset) => self.select_preset(preset, cx),
            PaletteAction::RunTrialPreview => self.start_trial_preview(cx),
            PaletteAction::DetectAutoTrim => self.trigger_trim_detection(cx),
            PaletteAction::ToggleApplyAutoTrim => self.toggle_auto_trim_suggestion(cx),
            PaletteAction::StartCompression => self.start_compress_from_loaded(cx),
            PaletteAction::ToggleTheme => self.toggle_theme(cx),
            PaletteAction::CycleLanguage => self.cycle_language(cx),
            PaletteAction::ToggleSendTo => self.toggle_sendto(cx),
            #[cfg(not(feature = "offline"))]
            PaletteAction::CheckUpdates => {
                let should_check = self.update_available.is_none();
                self.open_update_modal(should_check, window, cx);
            }
            PaletteAction::ResetToReady => self.reset_to_ready(cx),
        }
    }

    // ---- Sample Video Generation (Onboarding) ----

    fn start_generate_sample_video(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() || self.is_modal_blocking() || self.is_update_in_progress() {
            return;
        }
        let Some(paths) = self.ffmpeg.clone() else {
            return;
        };
        self.generating_sample = true;
        cx.notify();

        let rx = generate_sample_video_async(paths.ffmpeg);
        cx.spawn(async move |this, cx| {
            let res = rx
                .recv()
                .await
                .unwrap_or_else(|_| Err("Sample generator stopped unexpectedly.".into()));
            let _ = this.update(cx, |view, cx| {
                view.generating_sample = false;
                let loc = view.loc();
                match res {
                    Ok(sample_path) => {
                        view.show_toast(loc.get("onboarding.sample_loaded"), ToastKind::Success, cx);
                        view.load_paths_into_workspace(vec![sample_path], cx);
                    }
                    Err(err) => {
                        view.show_toast(
                            loc.format1("onboarding.sample_failed", &err),
                            ToastKind::Error,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ---- Load video into interactive staging workspace ----

    fn load_paths_into_workspace(&mut self, mut paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let Some(ffmpeg_paths) = self.ffmpeg.clone() else {
            return;
        };
        let first = paths.remove(0);
        let queued_extra = paths;

        self.workspace_gen = self.workspace_gen.wrapping_add(1);
        let gen_id = self.workspace_gen;
        self.probing_load = true;
        cx.notify();

        let (tx, rx) = async_channel::bounded::<Result<MediaInfo, String>>(1);
        let ffprobe = ffmpeg_paths.ffprobe.clone();
        let probe_path = first.clone();
        let _ = std::thread::Builder::new()
            .name("slimvid-probe-load".into())
            .spawn(move || {
                let res = probe_media(&ffprobe, &probe_path);
                let _ = tx.send_blocking(res);
            });

        cx.spawn(async move |this, cx| {
            let res = rx
                .recv()
                .await
                .unwrap_or_else(|_| Err("Probe worker stopped unexpectedly.".into()));
            let _ = this.update(cx, |view, cx| {
                if view.workspace_gen != gen_id {
                    return;
                }
                view.probing_load = false;
                match res {
                    Ok(info) => {
                        if let JobState::Loaded(old_ws) = &mut view.job_state {
                            old_ws.release_images(cx);
                        }
                        let dur = info.duration_secs;
                        let init_playhead = (dur * 0.35).min(2.0).clamp(0.0, (dur - 0.1).max(0.0));
                        let ws = LoadedWorkspace {
                            input_path: first.clone(),
                            queued_extra,
                            info: info.clone(),
                            trim: TrimRange::full(dur),
                            playhead_secs: init_playhead,
                            trim_detect: TrimDetectState::Idle,
                            auto_trim_applied: false,
                            source_frame: None,
                            trial_running: false,
                            trial_error: None,
                            trial_preview: None,
                            split_state: SplitPreviewState::default(),
                            timeline_bounds: Rc::new(Cell::new(None)),
                            timeline_dragging: false,
                            gen_id,
                        };
                        view.job_state = JobState::Loaded(Box::new(ws));
                        view.sync_window_feedback();
                        view.request_source_frame(gen_id, first.clone(), init_playhead, cx);
                        view.trigger_trim_detection(cx);
                    }
                    Err(err) => {
                        view.job_state = JobState::Error {
                            input_path: first,
                            message: err,
                        };
                        view.sync_window_feedback();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn request_source_frame(
        &mut self,
        gen_id: u64,
        input: PathBuf,
        timestamp_secs: f64,
        cx: &mut Context<Self>,
    ) {
        let Some(paths) = self.ffmpeg.clone() else {
            return;
        };
        let rx = extract_frame_png_async(paths.ffmpeg, input, timestamp_secs);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(png_bytes)) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                if let JobState::Loaded(ws) = &mut view.job_state
                    && ws.gen_id == gen_id
                {
                    if let Some(old) = ws.source_frame.take() {
                        old.remove_asset(cx);
                    }
                    ws.source_frame = Some(Arc::new(Image::from_bytes(ImageFormat::Png, png_bytes)));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn trigger_trim_detection(&mut self, cx: &mut Context<Self>) {
        let Some(paths) = self.ffmpeg.clone() else {
            return;
        };
        let (gen_id, input, dur, has_audio) = match &mut self.job_state {
            JobState::Loaded(ws) => {
                if matches!(ws.trim_detect, TrimDetectState::Scanning) {
                    return;
                }
                ws.trim_detect = TrimDetectState::Scanning;
                (
                    ws.gen_id,
                    ws.input_path.clone(),
                    ws.info.duration_secs,
                    ws.info.has_audio,
                )
            }
            _ => return,
        };
        cx.notify();

        let rx = detect_trim_suggestion_async(paths.ffmpeg, input, dur, has_audio);
        cx.spawn(async move |this, cx| {
            let res = rx
                .recv()
                .await
                .unwrap_or_else(|_| Err("Trim detector interrupted.".into()));
            let _ = this.update(cx, |view, cx| {
                if let JobState::Loaded(ws) = &mut view.job_state
                    && ws.gen_id == gen_id
                {
                    ws.trim_detect = match res {
                        Ok(Some(sug)) => TrimDetectState::Suggested(sug),
                        Ok(None) => TrimDetectState::NoneFound,
                        Err(e) => TrimDetectState::Error(e),
                    };
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn apply_auto_trim_suggestion(&mut self, cx: &mut Context<Self>) {
        let loc = self.loc();
        let applied_msg = if let JobState::Loaded(ws) = &mut self.job_state {
            if let TrimDetectState::Suggested(sug) = ws.trim_detect {
                ws.trim = sug.range.clamped(ws.info.duration_secs);
                ws.auto_trim_applied = true;
                ws.playhead_secs = ws
                    .playhead_secs
                    .clamp(ws.trim.start_secs, (ws.trim.end_secs - 0.1).max(ws.trim.start_secs));
                if let Some(trial) = ws.trial_preview.as_mut() {
                    trial.stale = true;
                }
                Some(loc.format2(
                    "trim.toast_applied",
                    &format!("{:.1}", ws.trim.start_secs),
                    &format!("{:.1}", ws.trim.end_secs),
                ))
            } else {
                None
            }
        } else {
            None
        };

        if let Some(msg) = applied_msg {
            self.show_toast(msg, ToastKind::Success, cx);
        }
    }

    fn reset_trim_range(&mut self, cx: &mut Context<Self>) {
        let loc = self.loc();
        let changed = if let JobState::Loaded(ws) = &mut self.job_state {
            ws.trim = TrimRange::full(ws.info.duration_secs);
            ws.auto_trim_applied = false;
            if let Some(trial) = ws.trial_preview.as_mut() {
                trial.stale = true;
            }
            true
        } else {
            false
        };
        if changed {
            self.show_toast(loc.get("trim.toast_reset"), ToastKind::Info, cx);
        }
    }

    fn toggle_auto_trim_suggestion(&mut self, cx: &mut Context<Self>) {
        let is_applied = matches!(&self.job_state, JobState::Loaded(ws) if ws.auto_trim_applied);
        if is_applied {
            self.reset_trim_range(cx);
        } else {
            self.apply_auto_trim_suggestion(cx);
        }
    }

    fn set_trim_in_at_playhead(&mut self, cx: &mut Context<Self>) {
        if let JobState::Loaded(ws) = &mut self.job_state {
            let next = TrimRange {
                start_secs: ws.playhead_secs,
                end_secs: ws.trim.end_secs,
            }
            .clamped(ws.info.duration_secs);
            ws.trim = next;
            ws.auto_trim_applied = false;
            if let Some(trial) = ws.trial_preview.as_mut() {
                trial.stale = true;
            }
            cx.notify();
        }
    }

    fn set_trim_out_at_playhead(&mut self, cx: &mut Context<Self>) {
        if let JobState::Loaded(ws) = &mut self.job_state {
            let next = TrimRange {
                start_secs: ws.trim.start_secs,
                end_secs: ws.playhead_secs,
            }
            .clamped(ws.info.duration_secs);
            ws.trim = next;
            ws.auto_trim_applied = false;
            if let Some(trial) = ws.trial_preview.as_mut() {
                trial.stale = true;
            }
            cx.notify();
        }
    }

    fn update_playhead_from_mouse(&mut self, mouse_x: Pixels, fetch_frame: bool, cx: &mut Context<Self>) {
        let req = if let JobState::Loaded(ws) = &mut self.job_state {
            if let Some(bounds) = ws.timeline_bounds.get() {
                let w = f32::from(bounds.size.width).max(1.0);
                let ratio =
                    ((f32::from(mouse_x) - f32::from(bounds.origin.x)) / w).clamp(0.0, 1.0);
                ws.playhead_secs = (ratio as f64) * ws.info.duration_secs;
                Some((ws.gen_id, ws.input_path.clone(), ws.playhead_secs))
            } else {
                None
            }
        } else {
            None
        };
        if let Some((gen_id, path, ts)) = req {
            if fetch_frame {
                self.request_source_frame(gen_id, path, ts, cx);
            }
            cx.notify();
        }
    }

    // ---- 3-Second Live Trial Compression & Split Preview ----

    fn current_encode_plan(&self, info: &MediaInfo, trim: TrimRange) -> Option<EncodePlan> {
        let encoder = self.encoder.unwrap_or(VideoEncoder::CpuX264);
        compute_encode_plan(
            info,
            trim.duration_secs(),
            self.settings.preset,
            self.settings.custom_target_mb,
            encoder,
        )
        .ok()
    }

    fn start_trial_preview(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() || self.is_modal_blocking() {
            return;
        }
        let Some(paths) = self.ffmpeg.clone() else {
            return;
        };
        let encoder = self.encoder.unwrap_or(VideoEncoder::CpuX264);

        let (gen_id, input, info, playhead, trim, plan) = match &mut self.job_state {
            JobState::Loaded(ws) => {
                if ws.trial_running {
                    return;
                }
                let Ok(plan) = compute_encode_plan(
                    &ws.info,
                    ws.trim.duration_secs(),
                    self.settings.preset,
                    self.settings.custom_target_mb,
                    encoder,
                ) else {
                    return;
                };
                ws.trial_running = true;
                ws.trial_error = None;
                (
                    ws.gen_id,
                    ws.input_path.clone(),
                    ws.info.clone(),
                    ws.playhead_secs,
                    ws.trim,
                    plan,
                )
            }
            _ => return,
        };
        cx.notify();

        let rx = run_trial_preview_async(paths, input, info, playhead, trim, plan, encoder);
        cx.spawn(async move |this, cx| {
            let res = rx
                .recv()
                .await
                .unwrap_or_else(|_| Err("3s trial preview worker stopped.".into()));
            let _ = this.update(cx, |view, cx| {
                if let JobState::Loaded(ws) = &mut view.job_state
                    && ws.gen_id == gen_id
                {
                    ws.trial_running = false;
                    match res {
                        Ok(TrialPreviewResult {
                            before_png,
                            after_png,
                            trial_start_secs,
                            trial_duration_secs,
                            trial_bytes,
                            estimated_final_bytes,
                            reduction_pct,
                            elapsed_ms,
                        }) => {
                            if let Some(old) = ws.trial_preview.take() {
                                old.before_img.remove_asset(cx);
                                old.after_img.remove_asset(cx);
                            }
                            ws.trial_preview = Some(TrialPreviewView {
                                before_img: Arc::new(Image::from_bytes(
                                    ImageFormat::Png,
                                    before_png,
                                )),
                                after_img: Arc::new(Image::from_bytes(
                                    ImageFormat::Png,
                                    after_png,
                                )),
                                trial_start_secs,
                                trial_bytes,
                                estimated_final_bytes,
                                reduction_pct,
                                trial_duration_secs,
                                elapsed_ms,
                                stale: false,
                            });
                            ws.trial_error = None;
                        }
                        Err(err) => {
                            ws.trial_error = Some(err);
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn start_compress_from_loaded(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() || self.is_update_in_progress() || self.ffmpeg.is_none() {
            return;
        }
        let (inputs, trim) = match &self.job_state {
            JobState::Loaded(ws) => {
                let trim = ws
                    .trim
                    .is_trimmed(ws.info.duration_secs)
                    .then_some(ws.trim);
                (ws.all_inputs(), trim)
            }
            _ => return,
        };
        if let JobState::Loaded(ws) = &mut self.job_state {
            ws.release_images(cx);
        }
        self.start_batch(inputs, trim, cx);
    }

    // ---- Self-updater ----

    #[cfg(not(feature = "offline"))]
    fn open_update_modal(
        &mut self,
        trigger_check: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_dialog_open {
            return;
        }
        self.palette.open = false;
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

    #[cfg(not(feature = "offline"))]
    fn close_update_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_update_in_progress() {
            return;
        }
        self.update_modal_open = false;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    #[cfg(not(feature = "offline"))]
    fn toggle_auto_check_updates(&mut self, cx: &mut Context<Self>) {
        self.settings.auto_check_updates = !self.settings.auto_check_updates;
        save_settings(&self.settings);
        cx.notify();
    }

    #[cfg(not(feature = "offline"))]
    fn open_update_fallback_page(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = updater::open_fallback_url() {
            self.update_state = UpdateUiState::Error(err);
            cx.notify();
        }
    }

    #[cfg(not(feature = "offline"))]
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

    #[cfg(not(feature = "offline"))]
    fn start_self_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.update_busy {
            return;
        }
        if self.is_busy() {
            self.update_state = UpdateUiState::Error(
                "Cannot update while compression or FFmpeg download is in progress.".into(),
            );
            cx.notify();
            return;
        }
        let Some(info) = self.update_available.clone() else {
            return;
        };
        if !info.can_self_update() {
            self.update_state = UpdateUiState::Error(
                "This release does not include self-update assets or SHA256SUMS.txt.".into(),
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
                                    "Restart cancelled because a task is in progress.".into(),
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
                    view.update_state =
                        UpdateUiState::Error("Update process was unexpectedly interrupted.".into());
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
            JobState::Loaded(ws) => (
                TaskbarState::None,
                format!("SlimVid — {}", file_name_display(&ws.input_path)),
            ),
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

    fn select_preset(&mut self, preset: Preset, cx: &mut Context<Self>) {
        if matches!(self.job_state, JobState::Running { .. }) || self.is_modal_blocking() {
            return;
        }
        if self.settings.preset != preset {
            self.settings.preset = preset;
            save_settings(&self.settings);
            self.mark_trial_stale();
        }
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
            let loc = self.loc();
            if matches!(self.job_state, JobState::Ready { .. }) {
                self.job_state = JobState::Ready {
                    notice: Some(loc.get("notice.no_clipboard").into()),
                };
                self.sync_window_feedback();
                cx.notify();
            } else {
                self.show_toast(loc.get("notice.no_clipboard"), ToastKind::Info, cx);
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

    fn on_drop_paths(
        &mut self,
        paths: &ExternalPaths,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
            let loc = self.loc();
            if matches!(self.job_state, JobState::Ready { .. }) {
                self.job_state = JobState::Ready {
                    notice: Some(loc.get("notice.unsupported").into()),
                };
                self.sync_window_feedback();
                cx.notify();
            } else {
                self.show_toast(loc.get("notice.unsupported"), ToastKind::Error, cx);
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

        self.load_paths_into_workspace(valid, cx);
    }

    fn start_batch(&mut self, inputs: Vec<PathBuf>, first_trim: Option<TrimRange>, cx: &mut Context<Self>) {
        let preset = self.settings.preset;
        let custom_mb = self.settings.custom_target_mb;
        let Some((batch, first)) = ActiveBatch::new(inputs, preset, custom_mb) else {
            return;
        };
        self.active_batch = Some(batch);
        self.start_compress_job(first, preset, custom_mb, first_trim, cx);
    }

    fn recompress_with_preset(
        &mut self,
        inputs: Vec<PathBuf>,
        preset: Preset,
        cx: &mut Context<Self>,
    ) {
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
        self.start_batch(inputs, None, cx);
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
            let notice = self.loc().get("notice.cancelled").to_string();
            self.job_state = JobState::Ready {
                notice: Some(notice),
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
                        ..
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
                    let batch_mb = batch.custom_target_mb;
                    self.start_compress_job(next_input, batch_preset, batch_mb, None, cx);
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
                trimmed,
            }) => JobState::Done {
                input_path,
                output_path,
                used_preset: preset,
                original_size,
                output_size,
                elapsed_secs,
                trimmed,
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

    fn start_compress_job(
        &mut self,
        input: PathBuf,
        preset: Preset,
        custom_target_mb: f64,
        trim: Option<TrimRange>,
        cx: &mut Context<Self>,
    ) {
        let Some(paths) = self.ffmpeg.clone() else {
            return;
        };
        let encoder = self.encoder.unwrap_or(VideoEncoder::CpuX264);
        let input_name = file_name_display(&input);
        let control = CompressionControl::new();
        let rx = start_compression(
            paths,
            input.clone(),
            preset,
            custom_target_mb,
            trim,
            encoder,
            Arc::clone(&control),
        );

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
                        trimmed,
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
                                trimmed,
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
                        let notice = view.loc().get("notice.cancelled").to_string();
                        view.job_state = JobState::Ready {
                            notice: Some(notice),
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
        self.workspace_gen = self.workspace_gen.wrapping_add(1);
        self.active_batch = None;
        if let JobState::Loaded(ws) = &mut self.job_state {
            ws.release_images(cx);
        }
        self.job_state = JobState::Ready { notice: None };
        self.sync_window_feedback();
        cx.notify();
    }

    // ---- Rendering ----

    fn render_top_bar(&self, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let loc = self.loc();
        let encoder_badge = if self.ffmpeg.is_some() {
            let (label, fg, bg) = if self.detecting_gpu {
                (loc.get("toolbar.detecting_gpu"), t.text_muted, t.card_elevated)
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
                    .px_2()
                    .py_1()
                    .rounded(px(999.0))
                    .bg(bg)
                    .border_1()
                    .border_color(t.border)
                    .text_size(px(11.0))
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
            ThemeMode::Dark => loc.get("toolbar.theme_light"),
            ThemeMode::Light => loc.get("toolbar.theme_dark"),
        };
        let lang_badge = self.settings.language.short_badge();
        let lang_tip: SharedString = loc.get("toolbar.lang_tooltip").into();
        let pal_tip: SharedString = loc.get("toolbar.palette_tooltip").into();

        let sendto_on = self.sendto_registered;
        let sendto_label = if sendto_on {
            loc.get("sendto.badge_on")
        } else {
            loc.get("sendto.badge_off")
        };
        let sendto_tip: SharedString = if sendto_on {
            loc.get("sendto.tooltip_registered").into()
        } else {
            loc.get("sendto.tooltip_not_registered").into()
        };

        #[cfg(not(feature = "offline"))]
        let update_checking =
            self.update_busy && matches!(self.update_state, UpdateUiState::Checking);
        #[cfg(not(feature = "offline"))]
        let available_version = self
            .update_available
            .as_ref()
            .map(|info| info.version.clone());
        #[cfg(not(feature = "offline"))]
        let has_update = available_version.is_some();
        #[cfg(not(feature = "offline"))]
        let update_tooltip: SharedString = match &available_version {
            Some(ver) => loc.format1("toolbar.update_available", ver).into(),
            None if update_checking => loc.get("toolbar.update_checking").into(),
            None => loc.get("toolbar.update_check").into(),
        };

        div()
            .h(px(44.0))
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
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(t.card_bg)
                            .border_1()
                            .border_color(t.border)
                            .text_size(px(10.0))
                            .text_color(t.text_muted)
                            .child(format!("v{CURRENT_VERSION}")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(6.0))
                    .children(encoder_badge)
                    .child(
                        div()
                            .id("btn-sendto-toggle")
                            .flex_shrink_0()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(if sendto_on { t.success_bg } else { t.card_bg })
                            .border_1()
                            .border_color(if sendto_on { t.success } else { t.border })
                            .text_size(px(11.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(if sendto_on {
                                t.success
                            } else {
                                t.text_secondary
                            })
                            .cursor_pointer()
                            .hover(move |s| {
                                s.bg(if sendto_on {
                                    t.success_bg
                                } else {
                                    t.card_hover
                                })
                                .border_color(if sendto_on { t.success } else { t.border_hover })
                            })
                            .tooltip(move |_window, cx| {
                                let text = sendto_tip.clone();
                                cx.new(move |_| SimpleTooltip { text, theme: t }).into()
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_sendto(cx)))
                            .child(sendto_label),
                    )
                    .child(
                        div()
                            .id("btn-lang-toggle")
                            .flex_shrink_0()
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(t.card_bg)
                            .border_1()
                            .border_color(t.border)
                            .text_size(px(11.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .hover(|s| s.bg(t.card_hover).border_color(t.border_hover))
                            .tooltip(move |_window, cx| {
                                let text = lang_tip.clone();
                                cx.new(move |_| SimpleTooltip { text, theme: t }).into()
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.cycle_language(cx)))
                            .child(lang_badge),
                    )
                    .child(
                        div()
                            .id("btn-command-palette")
                            .flex_shrink_0()
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(t.card_bg)
                            .border_1()
                            .border_color(t.border)
                            .text_size(px(11.0))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(t.accent)
                            .cursor_pointer()
                            .hover(|s| s.bg(t.card_hover).border_color(t.accent))
                            .tooltip(move |_window, cx| {
                                let text = pal_tip.clone();
                                cx.new(move |_| SimpleTooltip { text, theme: t }).into()
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_command_palette(window, cx);
                            }))
                            .child(">_"),
                    )
                    .when(cfg!(not(feature = "offline")), |el| {
                        #[cfg(not(feature = "offline"))]
                        {
                            el.child(
                                div()
                                    .id("btn-check-updates")
                                    .flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(4.0))
                                    .px(if has_update { px(7.0) } else { px(6.0) })
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .bg(if has_update { t.accent_soft } else { t.card_bg })
                                    .border_1()
                                    .border_color(if has_update { t.accent } else { t.border })
                                    .text_size(px(11.0))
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
                                    .child(div().text_size(px(12.0)).line_height(px(14.0)).child("↻"))
                                    .when_some(available_version, |el, ver| {
                                        el.child(
                                            div()
                                                .text_size(px(10.5))
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .child(format!("v{ver}")),
                                        )
                                    }),
                            )
                        }
                        #[cfg(feature = "offline")]
                        {
                            el
                        }
                    })
                    .child(
                        div()
                            .id("theme-toggle")
                            .flex_shrink_0()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(t.card_bg)
                            .border_1()
                            .border_color(t.border)
                            .text_size(px(11.0))
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .hover(|s| s.bg(t.card_hover).border_color(t.border_hover))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_theme(cx)))
                            .child(theme_label),
                    ),
            )
    }

    fn render_toast_bar(&self, t: Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let toast = self.toast.as_ref()?;
        let (bg, border, fg) = match toast.kind {
            ToastKind::Success => (t.success_bg, t.success, t.success),
            ToastKind::Error => (t.danger_bg, t.danger, t.danger),
            ToastKind::Info => (t.accent_soft, t.accent, t.accent),
        };
        Some(
            div()
                .id("inline-toast-bar")
                .w_full()
                .px_4()
                .py(px(6.0))
                .bg(bg)
                .border_b_1()
                .border_color(border)
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(fg)
                        .truncate()
                        .child(toast.text.clone()),
                )
                .child(
                    div()
                        .id("btn-dismiss-toast")
                        .flex_shrink_0()
                        .px(px(6.0))
                        .rounded(px(4.0))
                        .text_size(px(11.0))
                        .text_color(fg)
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| this.dismiss_toast(cx)))
                        .child("×"),
                ),
        )
    }

    fn render_preset_bar(&self, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let locked = matches!(self.job_state, JobState::Running { .. });
        let selected = self.settings.preset;
        let loc = self.loc();

        let custom_row = (selected == Preset::CustomMB).then(|| {
            let input_entity = self.custom_mb_input.clone();
            div()
                .w_full()
                .px_3()
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(t.card_bg)
                .border_1()
                .border_color(t.border)
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(t.text_secondary)
                                .child(loc.get("plan.custom_target_label")),
                        )
                        .child(
                            div()
                                .id("btn-mb-minus")
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(t.card_elevated)
                                .border_1()
                                .border_color(t.border)
                                .text_xs()
                                .text_color(t.text_primary)
                                .cursor_pointer()
                                .hover(|s| s.bg(t.card_hover).border_color(t.border_hover))
                                .on_click(cx.listener(|this, _, _, cx| this.nudge_custom_mb(-1.0, cx)))
                                .child("−"),
                        )
                        .child(div().w(px(74.0)).child(input_entity))
                        .child(
                            div()
                                .id("btn-mb-plus")
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(t.card_elevated)
                                .border_1()
                                .border_color(t.border)
                                .text_xs()
                                .text_color(t.text_primary)
                                .cursor_pointer()
                                .hover(|s| s.bg(t.card_hover).border_color(t.border_hover))
                                .on_click(cx.listener(|this, _, _, cx| this.nudge_custom_mb(1.0, cx)))
                                .child("+"),
                        )
                        .child(
                            div()
                                .id("btn-mb-apply")
                                .px(px(9.0))
                                .py(px(3.0))
                                .rounded(px(5.0))
                                .bg(t.accent_soft)
                                .border_1()
                                .border_color(t.accent)
                                .text_size(px(11.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(t.accent)
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.apply_custom_mb_from_input(true, cx);
                                }))
                                .child(loc.get("plan.apply")),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .children([1.5_f64, 5.0, 8.0, 25.0, 50.0].into_iter().map(|val| {
                            div()
                                .id(SharedString::from(format!("quick-mb-{val}")))
                                .flex_shrink_0()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .bg(t.card_elevated)
                                .border_1()
                                .border_color(t.border)
                                .text_size(px(10.5))
                                .text_color(t.text_muted)
                                .cursor_pointer()
                                .hover(|s| s.border_color(t.accent).text_color(t.text_primary))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.settings.custom_target_mb = val;
                                    save_settings(&this.settings);
                                    let txt = format_mb_input(val);
                                    this.custom_mb_input
                                        .update(cx, |inp, cx| inp.set_text_silent(txt, cx));
                                    this.mark_trial_stale();
                                    cx.notify();
                                }))
                                .child(format!("{}M", format_mb_input(val)))
                        })),
                )
        });

        let plan_banner = if let JobState::Loaded(ws) = &self.job_state {
            self.current_encode_plan(&ws.info, ws.trim).map(|plan| {
                let summary_text = match (plan.video_bitrate_kbps, plan.estimated_output_bytes) {
                    (Some(v_kbps), Some(est_bytes)) => {
                        if plan.audio_bitrate_kbps > 0 {
                            loc.format3(
                                "plan.bitrate_summary",
                                &v_kbps.to_string(),
                                &plan.audio_bitrate_kbps.to_string(),
                                &format_bytes(est_bytes),
                            )
                        } else {
                            loc.format2(
                                "plan.bitrate_summary_no_audio",
                                &v_kbps.to_string(),
                                &format_bytes(est_bytes),
                            )
                        }
                    }
                    _ => loc.format1(
                        "plan.balanced_summary",
                        &format!("{:.1}s", plan.effective_duration_secs),
                    ),
                };

                let rc_badge = plan.video_bitrate_kbps.map(|_| {
                    if plan.use_two_pass {
                        loc.get("plan.twopass_badge")
                    } else {
                        loc.get("plan.vbv_badge")
                    }
                });

                div()
                    .w_full()
                    .px_3()
                    .py(px(5.0))
                    .rounded(px(7.0))
                    .bg(t.card_elevated)
                    .border_1()
                    .border_color(t.border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.0))
                            .text_color(t.text_secondary)
                            .truncate()
                            .child(summary_text),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(5.0))
                            .when_some(plan.scale_max_height, |el, h| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded(px(999.0))
                                        .bg(t.warning_bg)
                                        .border_1()
                                        .border_color(t.warning)
                                        .text_size(px(10.0))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(t.warning)
                                        .child(loc.format1("plan.downscale_badge", &h.to_string())),
                                )
                            })
                            .when_some(rc_badge, |el, badge| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded(px(999.0))
                                        .bg(t.accent_soft)
                                        .border_1()
                                        .border_color(t.accent_border)
                                        .text_size(px(10.0))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(t.accent)
                                        .child(badge),
                                )
                            }),
                    )
            })
        } else {
            None
        };

        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .gap(px(6.0))
                    .children(Preset::ALL.into_iter().map(|preset| {
                        let active = preset == selected;
                        let bg = if active { t.accent_soft } else { t.card_bg };
                        let border = if active { t.accent } else { t.border };
                        let title_color = if active { t.accent } else { t.text_primary };
                        let label = self.preset_label(preset);
                        let sub = self.preset_subtitle(preset);

                        div()
                            .id(SharedString::from(format!("preset-{}", preset.id())))
                            .flex_1()
                            .min_w_0()
                            .py(px(6.0))
                            .px(px(6.0))
                            .rounded(px(9.0))
                            .bg(bg)
                            .border_1()
                            .border_color(border)
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(1.0))
                            .when(!locked, |el| {
                                el.cursor_pointer()
                                    .hover(|s| {
                                        s.border_color(if active { t.accent } else { t.border_hover })
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.select_preset(preset, cx);
                                    }))
                            })
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(title_color)
                                    .truncate()
                                    .child(label),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(t.text_muted)
                                    .truncate()
                                    .child(sub),
                            )
                    })),
            )
            .children(custom_row)
            .children(plan_banner)
    }

    fn render_copy_button(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        is_copied: bool,
        t: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let loc = self.loc();
        let label: SharedString = if is_copied {
            loc.get("done.copied").into()
        } else {
            label.into()
        };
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

    fn render_loaded_workspace(
        &self,
        ws: &LoadedWorkspace,
        t: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let loc = self.loc();
        let name = file_name_display(&ws.input_path);
        let res_text = match (ws.info.width, ws.info.height) {
            (Some(w), Some(h)) => format!("{w}×{h}"),
            _ => "--".into(),
        };
        let codec_text = ws
            .info
            .video_codec
            .as_deref()
            .unwrap_or("video")
            .to_uppercase();
        let meta_line = format!(
            "{} · {} · {} · {}",
            format_bytes(ws.info.file_size_bytes),
            res_text,
            format_duration(ws.info.duration_secs),
            codec_text
        );
        let extra_count = ws.queued_extra.len();
        let total_files = 1 + extra_count;

        // Auto-trim chip
        let trim_status_el = match &ws.trim_detect {
            TrimDetectState::Scanning => div()
                .text_size(px(11.0))
                .text_color(t.text_muted)
                .child(loc.get("trim.detecting"))
                .into_any_element(),
            TrimDetectState::Suggested(sug) => {
                if ws.auto_trim_applied {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .px(px(9.0))
                                .py(px(3.0))
                                .rounded(px(999.0))
                                .bg(t.success_bg)
                                .border_1()
                                .border_color(t.success)
                                .text_size(px(11.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(t.success)
                                .child(loc.format2(
                                    "trim.applied_chip",
                                    &format!("{:.1}", ws.trim.start_secs),
                                    &format!("{:.1}", ws.trim.end_secs),
                                )),
                        )
                        .child(
                            div()
                                .id("btn-undo-auto-trim")
                                .flex_shrink_0()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(t.card_elevated)
                                .border_1()
                                .border_color(t.border)
                                .text_size(px(10.5))
                                .text_color(t.text_secondary)
                                .cursor_pointer()
                                .hover(|s| s.bg(t.card_hover).border_color(t.border_hover))
                                .on_click(cx.listener(|this, _, _, cx| this.reset_trim_range(cx)))
                                .child(loc.get("loaded.reset_trim")),
                        )
                        .into_any_element()
                } else {
                    let chip_text = match (sug.lead_cut_secs > 0.05, sug.tail_cut_secs > 0.05) {
                        (true, true) => loc.format2(
                            "trim.suggest_both",
                            &format!("{:.1}", sug.lead_cut_secs),
                            &format!("{:.1}", sug.tail_cut_secs),
                        ),
                        (true, false) => {
                            loc.format1("trim.suggest_lead", &format!("{:.1}", sug.lead_cut_secs))
                        }
                        _ => loc.format1("trim.suggest_tail", &format!("{:.1}", sug.tail_cut_secs)),
                    };
                    div()
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .id("btn-apply-auto-trim")
                                .flex_shrink_0()
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(999.0))
                                .bg(t.warning_bg)
                                .border_1()
                                .border_color(t.warning)
                                .text_size(px(11.5))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(t.warning)
                                .cursor_pointer()
                                .hover(|s| {
                                    s.bg(t.accent_soft).border_color(t.accent).text_color(t.accent)
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.apply_auto_trim_suggestion(cx);
                                }))
                                .child(chip_text),
                        )
                        .into_any_element()
                }
            }
            TrimDetectState::NoneFound => div()
                .text_size(px(11.0))
                .text_color(t.text_muted)
                .child(loc.get("trim.none_found"))
                .into_any_element(),
            TrimDetectState::Error(err) => div()
                .text_size(px(11.0))
                .text_color(t.danger)
                .truncate()
                .child(truncate_chars(err, 64))
                .into_any_element(),
            TrimDetectState::Idle => div().into_any_element(),
        };

        // Preview images (if 3s trial ran -> before+after split, else single source frame)
        let (before_img, after_img) = match &ws.trial_preview {
            Some(tr) => (Some(Arc::clone(&tr.before_img)), Some(Arc::clone(&tr.after_img))),
            None => (ws.source_frame.as_ref().map(Arc::clone), None),
        };
        let aspect = ws.aspect_size();
        let split_ratio = ws.split_state.split_ratio;
        let split_bounds = Rc::clone(&ws.split_state.last_bounds);

        let trial_strip = if ws.trial_running {
            div()
                .text_size(px(11.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(t.accent)
                .child(loc.get("loaded.trial_running"))
                .into_any_element()
        } else if let Some(err) = &ws.trial_error {
            div()
                .text_size(px(11.0))
                .text_color(t.danger)
                .truncate()
                .child(truncate_chars(err, 90))
                .into_any_element()
        } else if let Some(trial) = &ws.trial_preview {
            let pct_str = if trial.reduction_pct >= 0.0 {
                format!("-{:.1}%", trial.reduction_pct)
            } else {
                format!("+{:.1}%", trial.reduction_pct.abs())
            };
            let est_label = loc.format2(
                "loaded.trial_est",
                &format_bytes(trial.estimated_final_bytes),
                &pct_str,
            );
            let good_reduction = trial.reduction_pct > 0.0;
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded(px(999.0))
                                .bg(if good_reduction {
                                    t.success_bg
                                } else {
                                    t.warning_bg
                                })
                                .border_1()
                                .border_color(if good_reduction { t.success } else { t.warning })
                                .text_size(px(11.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(if good_reduction { t.success } else { t.warning })
                                .child(est_label),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(t.text_muted)
                                .child(format!(
                                    "@{:.1}s · {:.1}s ({}) · {}ms",
                                    trial.trial_start_secs,
                                    trial.trial_duration_secs,
                                    format_bytes(trial.trial_bytes),
                                    trial.elapsed_ms
                                )),
                        ),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(if trial.stale { t.warning } else { t.text_muted })
                        .child(if trial.stale {
                            loc.get("loaded.trial_rerun")
                        } else {
                            loc.get("loaded.trial_hint")
                        }),
                )
                .into_any_element()
        } else {
            div()
                .text_size(px(11.0))
                .text_color(t.text_muted)
                .child(loc.get("loaded.preview_idle_hint"))
                .into_any_element()
        };

        // Timeline ratios
        let dur = ws.info.duration_secs.max(0.01);
        let start_frac = (ws.trim.start_secs / dur).clamp(0.0, 1.0) as f32;
        let width_frac = (ws.trim.duration_secs() / dur).clamp(0.01, 1.0) as f32;
        let playhead_frac = (ws.playhead_secs / dur).clamp(0.0, 1.0) as f32;
        let is_trimmed = ws.trim.is_trimmed(dur);
        let tl_bounds = Rc::clone(&ws.timeline_bounds);

        let timeline_label = loc
            .get("loaded.timeline_pos")
            .replace("{0}", &format!("{:.1}s", ws.playhead_secs))
            .replace("{1}", &format!("{:.1}s", ws.trim.start_secs))
            .replace("{2}", &format!("{:.1}s", ws.trim.end_secs))
            .replace("{3}", &format!("{:.1}s", ws.trim.duration_secs()));

        let compress_label = if total_files > 1 {
            loc.format1("loaded.compress_batch_btn", &total_files.to_string())
        } else {
            loc.get("loaded.compress_btn").to_string()
        };

        div()
            .flex_1()
            .min_h_0()
            .rounded(px(12.0))
            .bg(t.card_bg)
            .border_1()
            .border_color(t.border)
            .p(px(12.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.border_color(t.accent).bg(t.accent_soft)
            })
            // Header: filename + metadata + Change
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(t.text_primary)
                                    .truncate()
                                    .child(truncate_chars(&name, 38)),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.0))
                                    .text_color(t.text_muted)
                                    .child(meta_line),
                            )
                            .when(extra_count > 0, |el| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded(px(999.0))
                                        .bg(t.accent_soft)
                                        .text_size(px(10.5))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(t.accent)
                                        .child(loc.format1(
                                            "loaded.batch_badge",
                                            &extra_count.to_string(),
                                        )),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("btn-change-video")
                            .flex_shrink_0()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(t.card_elevated)
                            .border_1()
                            .border_color(t.border)
                            .text_size(px(11.0))
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .hover(|s| s.bg(t.card_hover).border_color(t.border_hover))
                            .on_click(cx.listener(|this, _, _, cx| this.reset_to_ready(cx)))
                            .child(loc.get("loaded.change_video")),
                    ),
            )
            // Auto-trim suggestion row
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(trim_status_el))
                    .child(
                        div()
                            .id("btn-detect-trim")
                            .flex_shrink_0()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(t.card_elevated)
                            .border_1()
                            .border_color(t.border)
                            .text_size(px(11.0))
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .hover(|s| s.bg(t.card_hover).border_color(t.accent))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.trigger_trim_detection(cx);
                            }))
                            .child(loc.get("trim.detect_btn")),
                    ),
            )
            // Split Before/After Preview Canvas
            .child(render_split_preview(
                before_img,
                after_img,
                aspect,
                split_ratio,
                loc.get("loaded.before_badge").into(),
                loc.get("loaded.after_badge").into(),
                loc.get("loaded.preview_idle_hint").into(),
                split_bounds,
                t,
                |this: &mut Self, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if let JobState::Loaded(ws) = &mut this.job_state {
                        ws.split_state.dragging = true;
                        ws.split_state.update_from_x(ev.position.x);
                        cx.notify();
                    }
                },
                |this: &mut Self, ev: &MouseMoveEvent, _, cx| {
                    if let JobState::Loaded(ws) = &mut this.job_state
                        && ws.split_state.dragging
                    {
                        ws.split_state.update_from_x(ev.position.x);
                        cx.notify();
                    }
                },
                |this: &mut Self, _: &MouseUpEvent, _, _| {
                    if let JobState::Loaded(ws) = &mut this.job_state {
                        ws.split_state.dragging = false;
                    }
                },
                cx,
            ))
            // 3s Trial telemetry strip
            .child(trial_strip)
            // Interactive Timeline + Trim Controls
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .id("video-timeline-track")
                            .relative()
                            .w_full()
                            .h(px(18.0))
                            .rounded(px(6.0))
                            .bg(t.track_bg)
                            .border_1()
                            .border_color(t.border)
                            .overflow_hidden()
                            .cursor(CursorStyle::PointingHand)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    if let JobState::Loaded(ws) = &mut this.job_state {
                                        ws.timeline_dragging = true;
                                    }
                                    this.update_playhead_from_mouse(ev.position.x, true, cx);
                                }),
                            )
                            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                                let dragging = matches!(
                                    &this.job_state,
                                    JobState::Loaded(ws) if ws.timeline_dragging
                                );
                                if dragging {
                                    this.update_playhead_from_mouse(ev.position.x, false, cx);
                                }
                            }))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                                    let was_dragging = if let JobState::Loaded(ws) =
                                        &mut this.job_state
                                    {
                                        let d = ws.timeline_dragging;
                                        ws.timeline_dragging = false;
                                        d
                                    } else {
                                        false
                                    };
                                    if was_dragging {
                                        this.update_playhead_from_mouse(ev.position.x, true, cx);
                                    }
                                }),
                            )
                            .on_mouse_up_out(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                                    let was_dragging = if let JobState::Loaded(ws) =
                                        &mut this.job_state
                                    {
                                        let d = ws.timeline_dragging;
                                        ws.timeline_dragging = false;
                                        d
                                    } else {
                                        false
                                    };
                                    if was_dragging {
                                        this.update_playhead_from_mouse(ev.position.x, true, cx);
                                    }
                                }),
                            )
                            .child(
                                canvas(
                                    move |bounds, _, _| {
                                        tl_bounds.set(Some(bounds));
                                    },
                                    |_, (), _, _| {},
                                )
                                .absolute()
                                .inset_0(),
                            )
                            // Highlighted active trim window
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(relative(start_frac))
                                    .w(relative(width_frac))
                                    .bg(t.accent_soft)
                                    .border_l_2()
                                    .border_r_2()
                                    .border_color(t.accent),
                            )
                            // Playhead vertical cursor
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(relative(playhead_frac))
                                    .w(px(2.5))
                                    .bg(t.text_primary),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(t.text_secondary)
                                    .child(timeline_label),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .id("btn-set-in")
                                            .flex_shrink_0()
                                            .px(px(7.0))
                                            .py(px(2.0))
                                            .rounded(px(5.0))
                                            .bg(t.card_elevated)
                                            .border_1()
                                            .border_color(t.border)
                                            .text_size(px(10.5))
                                            .text_color(t.text_secondary)
                                            .cursor_pointer()
                                            .hover(|s| s.bg(t.card_hover).border_color(t.accent))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.set_trim_in_at_playhead(cx);
                                            }))
                                            .child(loc.get("loaded.set_in")),
                                    )
                                    .child(
                                        div()
                                            .id("btn-set-out")
                                            .flex_shrink_0()
                                            .px(px(7.0))
                                            .py(px(2.0))
                                            .rounded(px(5.0))
                                            .bg(t.card_elevated)
                                            .border_1()
                                            .border_color(t.border)
                                            .text_size(px(10.5))
                                            .text_color(t.text_secondary)
                                            .cursor_pointer()
                                            .hover(|s| s.bg(t.card_hover).border_color(t.accent))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.set_trim_out_at_playhead(cx);
                                            }))
                                            .child(loc.get("loaded.set_out")),
                                    )
                                    .when(is_trimmed, |el| {
                                        el.child(
                                            div()
                                                .id("btn-reset-trim")
                                                .flex_shrink_0()
                                                .px(px(7.0))
                                                .py(px(2.0))
                                                .rounded(px(5.0))
                                                .bg(t.card_elevated)
                                                .border_1()
                                                .border_color(t.border)
                                                .text_size(px(10.5))
                                                .text_color(t.text_muted)
                                                .cursor_pointer()
                                                .hover(|s| {
                                                    s.bg(t.card_hover).border_color(t.border_hover)
                                                })
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.reset_trim_range(cx);
                                                }))
                                                .child(loc.get("loaded.reset_trim")),
                                        )
                                    }),
                            ),
                    ),
            )
            // Bottom primary action bar
            .child(
                div()
                    .pt(px(2.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .id("btn-trial-preview")
                            .flex_shrink_0()
                            .px(px(14.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(t.accent_soft)
                            .border_1()
                            .border_color(t.accent)
                            .text_size(px(12.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(t.accent)
                            .when(!ws.trial_running, |el| {
                                el.cursor_pointer()
                                    .hover(|s| s.bg(t.card_hover).border_color(t.accent_hover))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_trial_preview(cx);
                                    }))
                            })
                            .when(ws.trial_running, |el| el.opacity(0.6))
                            .child(if ws.trial_running {
                                loc.get("loaded.trial_running")
                            } else {
                                loc.get("loaded.trial_btn")
                            }),
                    )
                    .child(
                        div()
                            .id("btn-start-compress")
                            .flex_shrink_0()
                            .px(px(18.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(t.accent)
                            .text_size(px(12.5))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(t.accent_text)
                            .cursor_pointer()
                            .hover(|s| s.bg(t.accent_hover))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.start_compress_from_loaded(cx);
                            }))
                            .child(compress_label),
                    ),
            )
    }

    fn render_main_stage(&self, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let loc = self.loc();
        let selected_preset = self.settings.preset;
        let stage = match &self.job_state {
            JobState::Ready { notice } => {
                let gen_busy = self.generating_sample || self.probing_load;
                let sample_btn_label = if self.generating_sample {
                    loc.get("onboarding.generating_sample")
                } else if self.probing_load {
                    loc.get("notice.probing")
                } else {
                    loc.get("onboarding.try_sample")
                };

                div()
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
                            .text_lg()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(t.text_primary)
                            .child(loc.get("onboarding.drop_title")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(t.text_muted)
                            .text_center()
                            .child(loc.get("onboarding.drop_subtitle")),
                    )
                    .child(
                        div()
                            .mt_1()
                            .flex()
                            .items_center()
                            .gap_2p5()
                            .child(
                                div()
                                    .id("btn-try-sample")
                                    .px_5()
                                    .py_2()
                                    .rounded(px(8.0))
                                    .bg(t.accent)
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(t.accent_text)
                                    .when(!gen_busy, |el| {
                                        el.cursor_pointer()
                                            .hover(|s| s.bg(t.accent_hover))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.start_generate_sample_video(cx);
                                            }))
                                    })
                                    .when(gen_busy, |el| el.opacity(0.65))
                                    .child(sample_btn_label),
                            )
                            .child(
                                div()
                                    .id("btn-browse-video")
                                    .px_4()
                                    .py_2()
                                    .rounded(px(8.0))
                                    .bg(t.card_elevated)
                                    .border_1()
                                    .border_color(t.border)
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(t.text_primary)
                                    .when(!gen_busy, |el| {
                                        el.cursor_pointer()
                                            .hover(|s| {
                                                s.bg(t.card_hover).border_color(t.border_hover)
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.browse_video_file(cx);
                                            }))
                                    })
                                    .child(loc.get("onboarding.browse")),
                            ),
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
                            .child("MP4 · MOV · MKV · WebM · AVI · M4V · WMV"),
                    )
                    // 3 Keycap Shortcuts (deku-ux-kit 3-second onboarding)
                    .child(
                        div()
                            .mt_2()
                            .pt_2()
                            .border_t_1()
                            .border_color(t.border)
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_4()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(keycap("Ctrl+O", t))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(t.text_muted)
                                            .child(loc.get("onboarding.shortcut_open")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(keycap("Ctrl+K", t))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(t.text_muted)
                                            .child(loc.get("onboarding.shortcut_palette")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(keycap("F5", t))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(t.text_muted)
                                            .child(loc.get("onboarding.shortcut_compress")),
                                    ),
                            ),
                    )
                    .into_any_element()
            }
            JobState::Loaded(ws) => self.render_loaded_workspace(ws, t, cx).into_any_element(),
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
                let preset_name = self.preset_label(*preset);
                let meta = match (*original_size, *duration_secs) {
                    (Some(sz), Some(dur)) => format!(
                        "{} · {} · {}",
                        format_bytes(sz),
                        format_duration(dur),
                        preset_name
                    ),
                    _ => loc.format1("running.probing", &preset_name),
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
                        loc.format3("running.telemetry", &pct, &spd, &eta)
                    }
                    None => loc.get("running.starting").into(),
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
                                            .child(truncate_chars(input_name, 48)),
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
                                    .child(if cancelling {
                                        loc.get("running.cancelling")
                                    } else {
                                        loc.get("running.cancel")
                                    }),
                            ),
                    )
                    .into_any_element()
            }
            JobState::Done {
                input_path,
                output_path,
                used_preset,
                original_size,
                output_size,
                elapsed_secs,
                trimmed,
                copied,
            } => {
                let saved_pct = if *original_size > 0 {
                    (1.0 - (*output_size as f64 / *original_size as f64)) * 100.0
                } else {
                    0.0
                };
                let badge = if saved_pct > 0.0 {
                    loc.format2(
                        "done.saved",
                        &format!("{saved_pct:.1}"),
                        &format!("{elapsed_secs:.1}"),
                    )
                } else if *trimmed {
                    loc.format1("done.trimmed_saved", &format!("{elapsed_secs:.1}"))
                } else {
                    loc.format2("done.saved", "0.0", &format!("{elapsed_secs:.1}"))
                };
                let out_name = file_name_display(output_path);
                let reveal_path = output_path.clone();
                let recompress_input = input_path.clone();
                let preset_changed = selected_preset != *used_preset;
                let is_copied = *copied;
                let selected_label = self.preset_label(selected_preset);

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
                            .child(badge),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(t.text_primary)
                            .child(truncate_chars(&out_name, 52)),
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
                            .child(self.render_copy_button(
                                "btn-copy-file",
                                loc.get("done.copy_file"),
                                is_copied,
                                t,
                                cx,
                            ))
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
                                    .child(loc.get("done.show_folder")),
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
                                    .child(loc.format1("done.rerun", &selected_label))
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
                                    .child(loc.get("done.another"))
                            }),
                    )
                    .into_any_element()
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
                let selected_label = self.preset_label(selected_preset);

                let (badge_text, badge_fg, badge_bg, card_border) = if *compressed_count > 0 {
                    (
                        loc.format3(
                            "done.batch_saved",
                            &format!("{saved_pct:.1}"),
                            &compressed_count.to_string(),
                            &format!("{total_elapsed_secs:.1}"),
                        ),
                        t.success,
                        t.success_bg,
                        t.success,
                    )
                } else if *failed_count > 0 {
                    (
                        loc.format1("done.batch_failed", &failed_count.to_string()),
                        t.danger,
                        t.danger_bg,
                        t.danger,
                    )
                } else {
                    (
                        loc.get("done.batch_compact").into(),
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
                    summary_parts.push(format!("{overshoot_count} kept"));
                }
                if *failed_count > 0 {
                    summary_parts.push(format!("{failed_count} failed"));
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
                            .child(loc.format1("done.batch_count", &input_paths.len().to_string())),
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
                                    loc.get("done.copy_file").to_string()
                                } else {
                                    loc.format1("done.copy_n_files", &output_paths.len().to_string())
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
                                    .child(loc.get("done.show_folder"))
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
                                    .child(loc.format1("done.rerun", &selected_label))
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
                                    .child(loc.get("done.another"))
                            }),
                    )
                    .into_any_element()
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
                    Some(Preset::Discord10MB)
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
                            .child(loc.get("overshoot.badge")),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(t.text_primary)
                            .child(truncate_chars(input_name, 48)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(t.text_secondary)
                            .text_center()
                            .child(loc.format2(
                                "overshoot.detail",
                                &format_bytes(*output_size),
                                &format_bytes(*original_size),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .children(alt_preset.map(|target| {
                                let t_label = self.preset_label(target);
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
                                    .child(loc.format1("overshoot.try_preset", &t_label))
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
                                    .child(loc.get("done.another")),
                            ),
                    )
                    .into_any_element()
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
                            .child(loc.get("error.badge")),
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
                                    .child(loc.get("error.retry")),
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
                                    .child(loc.get("error.back")),
                            ),
                    )
                    .into_any_element()
            }
        };

        div()
            .flex_1()
            .min_h_0()
            .p_3p5()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(self.render_preset_bar(t, cx))
            .child(stage)
    }

    fn render_setup_view(&self, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let loc = self.loc();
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
                                .child(loc.get("setup.download")),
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
                                .child(loc.get("setup.locate")),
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
                                    .child(if cancelling {
                                        loc.get("running.cancelling")
                                    } else {
                                        loc.get("running.cancel")
                                    }),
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
                    .w(px(520.0))
                    .max_w_full()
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
                                    .child(loc.get("setup.title")),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(t.text_secondary)
                                    .child(loc.get("setup.desc")),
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

    #[cfg(not(feature = "offline"))]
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
                    .p(px(10.0))
                    .rounded(px(7.0))
                    .bg(t.card_bg)
                    .border_1()
                    .border_color(t.border)
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(div().text_size(px(12.0)).text_color(t.text_primary).child(status_line))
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
                        .text_size(px(11.5))
                        .text_color(t.text_primary)
                        .child(msg),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("btn-update-err-later")
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .bg(t.card_bg)
                                .border_1()
                                .border_color(t.border)
                                .text_size(px(12.0))
                                .text_color(t.text_secondary)
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_update_modal(window, cx);
                                }))
                                .child("Later"),
                        )
                        .child(
                            div()
                                .id("btn-update-err-retry")
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .bg(t.accent)
                                .text_size(px(12.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(t.accent_text)
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.start_update_check(true, cx);
                                }))
                                .child("Retry"),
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
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("btn-update-recheck")
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .bg(t.card_bg)
                                    .border_1()
                                    .border_color(t.border)
                                    .text_size(px(12.0))
                                    .text_color(t.text_primary)
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_update_check(true, cx);
                                    }))
                                    .child("Check for Updates"),
                            )
                            .child(
                                div()
                                    .id("btn-update-idle-close")
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .bg(t.accent)
                                    .text_size(px(12.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(t.accent_text)
                                    .cursor_pointer()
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
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_auto_check_updates(cx);
                                        }))
                                        .child(if auto_on { "ON" } else { "OFF" }),
                                ),
                        ),
                ),
        )
    }
}

impl Render for MainView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme();
        let loc = self.loc();
        let body = if self.ffmpeg.is_some() {
            self.render_main_stage(t, cx).into_any_element()
        } else {
            self.render_setup_view(t, cx).into_any_element()
        };

        let palette_overlay = if self.palette.open {
            let items = self.build_palette_items();
            let labels = PaletteLabels {
                empty_message: loc.get("palette.empty").into(),
                hint_navigate: loc.get("palette.hint_navigate").into(),
                hint_run: loc.get("palette.hint_run").into(),
                hint_close: loc.get("palette.hint_close").into(),
            };
            render_command_palette(
                &self.palette,
                &items,
                t,
                labels,
                |this: &mut Self, window, cx| this.close_command_palette(window, cx),
                |this: &mut Self, _: &PaletteSelectPrev, _, cx| {
                    let items = this.build_palette_items();
                    let len = filter_items(&items, this.palette.query(cx)).len();
                    this.palette.move_selection(-1, len);
                    cx.notify();
                },
                |this: &mut Self, _: &PaletteSelectNext, _, cx| {
                    let items = this.build_palette_items();
                    let len = filter_items(&items, this.palette.query(cx)).len();
                    this.palette.move_selection(1, len);
                    cx.notify();
                },
                |this: &mut Self, pos, cx| {
                    if this.palette.selected_index != pos {
                        this.palette.selected_index = pos;
                        cx.notify();
                    }
                },
                |this: &mut Self, action, window, cx| {
                    this.execute_palette_action(action, window, cx);
                },
                cx,
            )
        } else {
            None
        };

        div()
            .id("slimvid-root")
            .key_context("SlimVidMain")
            .font_family(loc.lang().font_family())
            .track_focus(&self.focus_handle)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.focus_handle, cx);
                }),
            )
            .on_action(cx.listener(Self::on_paste_files))
            .on_action(cx.listener(Self::on_copy_output))
            .on_action(cx.listener(Self::on_open_video_dialog))
            .on_action(cx.listener(Self::on_toggle_command_palette))
            .on_action(cx.listener(Self::on_start_compress_action))
            .on_action(cx.listener(Self::on_close_overlay))
            .on_drop(cx.listener(Self::on_drop_paths))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.text_primary)
            .child(self.render_top_bar(t, cx))
            .children(self.render_toast_bar(t, cx))
            .child(body)
            .when(cfg!(not(feature = "offline")), |el| {
                #[cfg(not(feature = "offline"))]
                {
                    el.children(self.render_update_modal(t, cx))
                }
                #[cfg(feature = "offline")]
                {
                    el
                }
            })
            .children(palette_overlay)
    }
}

fn format_mb_input(mb: f64) -> String {
    if (mb - mb.round()).abs() < 0.05 {
        format!("{:.0}", mb.round())
    } else {
        format!("{mb:.1}")
    }
}

#[cfg(not(feature = "offline"))]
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
        assert!(ActiveBatch::new(Vec::new(), Preset::Balanced, 8.0).is_none());

        let (mut batch, first) = ActiveBatch::new(
            vec![PathBuf::from("a.mp4"), PathBuf::from("b.mp4")],
            Preset::Discord10MB,
            8.0,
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

    #[test]
    fn format_mb_input_keeps_clean_numbers() {
        assert_eq!(format_mb_input(8.0), "8");
        assert_eq!(format_mb_input(1.5), "1.5");
        assert_eq!(format_mb_input(12.26), "12.3");
    }
}
