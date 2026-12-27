use serde::{Deserialize, Deserializer, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
pub enum AppLanguage {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "ja")]
    Japanese,
    #[serde(rename = "en")]
    English,
    #[serde(rename = "zh-CN")]
    ChineseSimplified,
}

impl<'de> Deserialize<'de> for AppLanguage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let val = serde_json::Value::deserialize(deserializer)?;
        Ok(match val {
            serde_json::Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "ja" | "japanese" => Self::Japanese,
                "en" | "english" => Self::English,
                "zh" | "zh-cn" | "zh_cn" | "zh-hans" | "chinesesimplified" => {
                    Self::ChineseSimplified
                }
                _ => Self::Auto,
            },
            _ => Self::Auto,
        })
    }
}

impl AppLanguage {
    #[cfg(test)]
    pub const CONCRETE: [Self; 3] = [Self::Japanese, Self::English, Self::ChineseSimplified];

    pub fn resolve(self) -> Self {
        if self != Self::Auto {
            return self;
        }
        resolve_locale_name(&crate::win32::system_locale_name())
    }

    pub fn cycle_next(self) -> Self {
        match self.resolve() {
            Self::Japanese => Self::English,
            Self::English => Self::ChineseSimplified,
            Self::ChineseSimplified => Self::Japanese,
            Self::Auto => Self::English,
        }
    }

    pub fn short_badge(self) -> &'static str {
        match self.resolve() {
            Self::Japanese => "JA",
            Self::English => "EN",
            Self::ChineseSimplified => "中文",
            Self::Auto => "EN",
        }
    }

    pub fn native_name(self) -> &'static str {
        match self.resolve() {
            Self::Japanese => "日本語",
            Self::English => "English",
            Self::ChineseSimplified => "简体中文",
            Self::Auto => "English",
        }
    }

    pub fn font_family(self) -> &'static str {
        match self.resolve() {
            Self::Japanese => "Yu Gothic UI",
            Self::ChineseSimplified => "Microsoft YaHei UI",
            _ => "Segoe UI",
        }
    }
}

pub fn resolve_locale_name(locale: &str) -> AppLanguage {
    let lc = locale.trim().to_ascii_lowercase();
    if lc.starts_with("ja") {
        AppLanguage::Japanese
    } else if lc.starts_with("zh") {
        AppLanguage::ChineseSimplified
    } else {
        AppLanguage::English
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Localizer {
    lang: AppLanguage,
}

impl Localizer {
    pub fn new(lang: AppLanguage) -> Self {
        Self {
            lang: lang.resolve(),
        }
    }

    pub fn lang(self) -> AppLanguage {
        self.lang
    }

    pub fn get(self, key: &str) -> &'static str {
        lookup(self.lang, key).unwrap_or_else(|| lookup(AppLanguage::English, key).unwrap_or(""))
    }

    pub fn format1(self, key: &str, a: &str) -> String {
        self.get(key).replace("{0}", a)
    }

    pub fn format2(self, key: &str, a: &str, b: &str) -> String {
        self.get(key).replace("{0}", a).replace("{1}", b)
    }

    pub fn format3(self, key: &str, a: &str, b: &str, c: &str) -> String {
        self.get(key)
            .replace("{0}", a)
            .replace("{1}", b)
            .replace("{2}", c)
    }
}

macro_rules! i18n_table {
    ($( $key:literal => { ja: $ja:literal, en: $en:literal, zh: $zh:literal } ),* $(,)?) => {
        #[cfg(test)]
        const ALL_KEYS: &[&str] = &[ $( $key ),* ];

        fn lookup(lang: AppLanguage, key: &str) -> Option<&'static str> {
            match key {
                $(
                    $key => Some(match lang {
                        AppLanguage::Japanese => $ja,
                        AppLanguage::ChineseSimplified => $zh,
                        AppLanguage::English | AppLanguage::Auto => $en,
                    }),
                )*
                _ => None,
            }
        }
    };
}

i18n_table! {
    // Top bar
    "toolbar.detecting_gpu" => {
        ja: "GPU 検出中...",
        en: "Detecting GPU...",
        zh: "检测 GPU 中..."
    },
    "toolbar.palette_tooltip" => {
        ja: "コマンドパレット (Ctrl+K)",
        en: "Command Palette (Ctrl+K)",
        zh: "命令面板 (Ctrl+K)"
    },
    "toolbar.lang_tooltip" => {
        ja: "表示言語を切替 (日本語 / English / 简体中文)",
        en: "Switch language (JA / EN / 简体中文)",
        zh: "切换界面语言 (JA / EN / 简体中文)"
    },
    "toolbar.theme_dark" => {
        ja: "ダーク",
        en: "Dark",
        zh: "深色"
    },
    "toolbar.theme_light" => {
        ja: "ライト",
        en: "Light",
        zh: "浅色"
    },
    "toolbar.update_available" => {
        ja: "アップデートあり: v{0}",
        en: "Update available: v{0}",
        zh: "发现新版本: v{0}"
    },
    "toolbar.update_checking" => {
        ja: "更新を確認中...",
        en: "Checking for updates...",
        zh: "正在检查更新..."
    },
    "toolbar.update_check" => {
        ja: "更新を確認",
        en: "Check for updates",
        zh: "检查更新"
    },

    // SendTo
    "sendto.badge_on" => {
        ja: "送る ✓",
        en: "SendTo ✓",
        zh: "发送到 ✓"
    },
    "sendto.badge_off" => {
        ja: "送る",
        en: "SendTo",
        zh: "发送到"
    },
    "sendto.tooltip_registered" => {
        ja: "エクスプローラー「送る」登録済み（クリックで解除）",
        en: "Registered in Explorer SendTo (click to remove)",
        zh: "已注册到资源管理器「发送到」（点击移除）"
    },
    "sendto.tooltip_not_registered" => {
        ja: "エクスプローラー「送る」に登録（右クリック起動）",
        en: "Register in Explorer SendTo (right-click launch)",
        zh: "注册到资源管理器「发送到」（右键快速打开）"
    },
    "sendto.toast_registered" => {
        ja: "エクスプローラー「送る」に SlimVid を登録しました",
        en: "Registered SlimVid in Explorer 'Send to' menu",
        zh: "已将 SlimVid 注册到资源管理器「发送到」菜单"
    },
    "sendto.toast_unregistered" => {
        ja: "エクスプローラー「送る」から SlimVid を解除しました",
        en: "Removed SlimVid from Explorer 'Send to' menu",
        zh: "已从资源管理器「发送到」菜单移除 SlimVid"
    },
    "sendto.toast_failed" => {
        ja: "「送る」の更新に失敗しました: {0}",
        en: "SendTo update failed: {0}",
        zh: "更新「发送到」失败: {0}"
    },

    // Presets
    "preset.balanced.label" => {
        ja: "バランス",
        en: "Balanced",
        zh: "均衡画质"
    },
    "preset.balanced.sub" => {
        ja: "高画質・標準圧縮",
        en: "High quality",
        zh: "高画质标准压缩"
    },
    "preset.discord.label" => {
        ja: "Discord 10MB",
        en: "Discord 10MB",
        zh: "Discord 10MB"
    },
    "preset.discord.sub" => {
        ja: "安全枠 9.5 MB",
        en: "9.5 MB safe cap",
        zh: "安全上限 9.5 MB"
    },
    "preset.blog.label" => {
        ja: "ブログ 2MB",
        en: "Blog 2MB",
        zh: "博客 2MB"
    },
    "preset.blog.sub" => {
        ja: "720p · 1.9 MB",
        en: "720p · 1.9 MB",
        zh: "720p · 1.9 MB"
    },
    "preset.xsns.label" => {
        ja: "X / SNS",
        en: "X / SNS",
        zh: "X / 社交"
    },
    "preset.xsns.sub" => {
        ja: "15 MB 以内",
        en: "Under 15 MB",
        zh: "15 MB 以内"
    },
    "preset.custom.label" => {
        ja: "カスタム MB",
        en: "Custom MB",
        zh: "自定义 MB"
    },
    "preset.custom.sub" => {
        ja: "目標 {0} MB",
        en: "Target {0} MB",
        zh: "目标 {0} MB"
    },

    // Custom MB & bitrate plan banner
    "plan.custom_target_label" => {
        ja: "目標容量 (MB):",
        en: "Target Size (MB):",
        zh: "目标大小 (MB):"
    },
    "plan.apply" => {
        ja: "適用",
        en: "Apply",
        zh: "应用"
    },
    "plan.bitrate_summary" => {
        ja: "自動計算: 映像 {0} kbps + 音声 {1} kbps · 予想サイズ {2}",
        en: "Auto bitrate: Video {0} kbps + Audio {1} kbps · Est. {2}",
        zh: "自动码率: 视频 {0} kbps + 音频 {1} kbps · 预计 {2}"
    },
    "plan.bitrate_summary_no_audio" => {
        ja: "自動計算: 映像 {0} kbps (無音) · 予想サイズ {1}",
        en: "Auto bitrate: Video {0} kbps (no audio) · Est. {1}",
        zh: "自动码率: 视频 {0} kbps (无音轨) · 预计 {1}"
    },
    "plan.balanced_summary" => {
        ja: "画質優先 (CRF/CQ 自動制御) · トリム尺 {0}",
        en: "Quality mode (CRF/CQ auto) · Duration {0}",
        zh: "画质优先 (CRF/CQ 自动控制) · 时长 {0}"
    },
    "plan.downscale_badge" => {
        ja: "自動リサイズ → {0}p",
        en: "Auto scale → {0}p",
        zh: "自动缩放 → {0}p"
    },
    "plan.twopass_badge" => {
        ja: "2パス高精度",
        en: "2-Pass",
        zh: "二遍精准码率"
    },
    "plan.vbv_badge" => {
        ja: "VBV 制御",
        en: "VBV Cap",
        zh: "VBV 码控"
    },

    // Onboarding / Ready empty state
    "onboarding.drop_title" => {
        ja: "動画ファイルをここにドロップ",
        en: "Drop video(s) here",
        zh: "将视频文件拖放到此处"
    },
    "onboarding.drop_subtitle" => {
        ja: "Ctrl+V で貼り付け、ファイル選択、またはサンプル動画ですぐ試せます",
        en: "Press Ctrl+V to paste, browse files, or try a generated sample video",
        zh: "按 Ctrl+V 粘贴、浏览选择文件，或一键生成示例视频立即体验"
    },
    "onboarding.browse" => {
        ja: "動画を選択...",
        en: "Browse Video...",
        zh: "选择视频..."
    },
    "onboarding.try_sample" => {
        ja: "サンプル動画で試す",
        en: "Try Sample Video",
        zh: "使用示例视频体验"
    },
    "onboarding.generating_sample" => {
        ja: "サンプル動画を生成中...",
        en: "Generating sample video...",
        zh: "正在生成示例视频..."
    },
    "onboarding.sample_loaded" => {
        ja: "6秒サンプル動画を生成・読み込みました（冒頭/末尾の静止フレーム付き）",
        en: "Generated & loaded 6s sample video (with leading/trailing still frames)",
        zh: "已生成并加载 6 秒示例视频（含片头/片尾静止画面）"
    },
    "onboarding.sample_failed" => {
        ja: "サンプル動画の生成に失敗しました: {0}",
        en: "Failed to generate sample video: {0}",
        zh: "生成示例视频失败: {0}"
    },
    "onboarding.shortcut_open" => {
        ja: "動画を開く",
        en: "Open",
        zh: "打开视频"
    },
    "onboarding.shortcut_palette" => {
        ja: "コマンド",
        en: "Commands",
        zh: "命令面板"
    },
    "onboarding.shortcut_compress" => {
        ja: "圧縮開始",
        en: "Compress",
        zh: "开始压缩"
    },
    "notice.no_clipboard" => {
        ja: "クリップボードに動画ファイルがありません。エクスプローラーでコピーしてください。",
        en: "No video file found on clipboard. Copy a video in Explorer first.",
        zh: "剪贴板中未找到视频文件，请先在资源管理器中复制视频。"
    },
    "notice.unsupported" => {
        ja: "対応している動画ファイル (MP4, MOV, MKV, WebM, AVI 等) を指定してください。",
        en: "Please drop or paste a supported video file (MP4, MOV, MKV, WebM, AVI).",
        zh: "请拖放或粘贴受支持的视频文件 (MP4, MOV, MKV, WebM, AVI)。"
    },
    "notice.cancelled" => {
        ja: "圧縮をキャンセルしました。",
        en: "Compression cancelled.",
        zh: "已取消压缩。"
    },
    "notice.probing" => {
        ja: "動画を解析中...",
        en: "Analyzing video...",
        zh: "正在解析视频..."
    },

    // Loaded workspace (Timeline, Auto-Trim, 3s Live Preview)
    "loaded.batch_badge" => {
        ja: "他 {0} 件待機中",
        en: "+{0} more queued",
        zh: "另有 {0} 个排队中"
    },
    "loaded.change_video" => {
        ja: "別の動画",
        en: "Change",
        zh: "更换视频"
    },
    "loaded.compress_btn" => {
        ja: "圧縮開始 (F5)",
        en: "Compress (F5)",
        zh: "开始压缩 (F5)"
    },
    "loaded.compress_batch_btn" => {
        ja: "{0} 件を一括圧縮 (F5)",
        en: "Compress All ({0}) (F5)",
        zh: "批量压缩 {0} 个 (F5)"
    },
    "loaded.trial_btn" => {
        ja: "3秒ライブ試し圧縮",
        en: "3s Live Preview",
        zh: "3 秒实时试压对比"
    },
    "loaded.trial_running" => {
        ja: "3秒試し圧縮を実行中...",
        en: "Running 3s trial encode...",
        zh: "正在执行 3 秒试压..."
    },
    "loaded.trial_rerun" => {
        ja: "設定変更あり・再試作",
        en: "Re-run 3s Preview",
        zh: "重新 3 秒试压"
    },
    "loaded.trial_est" => {
        ja: "3秒実測 → 推定最終 {0} ({1})",
        en: "3s trial → Est. final {0} ({1})",
        zh: "3 秒实测 → 预计最终 {0} ({1})"
    },
    "loaded.trial_hint" => {
        ja: "境界線をドラッグして圧縮前後の画質を比較できます",
        en: "Drag the divider line to compare before & after quality",
        zh: "拖动分割线可对比压缩前后画质"
    },
    "loaded.preview_idle_hint" => {
        ja: "「3秒ライブ試し圧縮」を押すと現在位置から3秒だけ試作し、前後画質と推定サイズを確認できます",
        en: "Click '3s Live Preview' to test-encode 3 seconds from playhead and compare quality & size",
        zh: "点击「3 秒实时试压对比」将从当前位置试压 3 秒，即时查看画质对比与预计大小"
    },
    "loaded.before_badge" => {
        ja: "圧縮前 (元)",
        en: "Original",
        zh: "压缩前 (原片)"
    },
    "loaded.after_badge" => {
        ja: "圧縮後 (3秒試作)",
        en: "Compressed (3s)",
        zh: "压缩后 (3秒试压)"
    },
    "loaded.timeline_pos" => {
        ja: "再生位置 {0} · トリム {1} – {2} ({3})",
        en: "Playhead {0} · Trim {1} – {2} ({3})",
        zh: "位置 {0} · 裁剪 {1} – {2} ({3})"
    },
    "loaded.set_in" => {
        ja: "開始点",
        en: "Set In",
        zh: "设起点"
    },
    "loaded.set_out" => {
        ja: "終了点",
        en: "Set Out",
        zh: "设终点"
    },
    "loaded.reset_trim" => {
        ja: "トリム解除",
        en: "Reset Trim",
        zh: "重置裁剪"
    },

    // Auto-trim suggestion
    "trim.detect_btn" => {
        ja: "静止/無音検出",
        en: "Detect Still/Silence",
        zh: "检测静止/静音"
    },
    "trim.detecting" => {
        ja: "冒頭・末尾の静止/無音を検出中...",
        en: "Scanning intro/outro still & silence...",
        zh: "正在检测片头/片尾静止与静音..."
    },
    "trim.suggest_both" => {
        ja: "✂ 冒頭 {0}s・末尾 {1}s の静止をカット",
        en: "✂ Cut intro {0}s & outro {1}s still",
        zh: "✂ 裁剪片头 {0}s 和片尾 {1}s 静止画面"
    },
    "trim.suggest_lead" => {
        ja: "✂ 冒頭 {0}s の静止をカット",
        en: "✂ Cut intro {0}s still",
        zh: "✂ 裁剪片头 {0}s 静止画面"
    },
    "trim.suggest_tail" => {
        ja: "✂ 末尾 {0}s の静止をカット",
        en: "✂ Cut outro {0}s still",
        zh: "✂ 裁剪片尾 {0}s 静止画面"
    },
    "trim.applied_chip" => {
        ja: "✓ 自動トリム適用済み ({0}s – {1}s)",
        en: "✓ Auto-trim applied ({0}s – {1}s)",
        zh: "✓ 已应用自动裁剪 ({0}s – {1}s)"
    },
    "trim.none_found" => {
        ja: "冒頭・末尾にカット対象の静止/無音区間は見つかりませんでした",
        en: "No leading/trailing still or silent segments detected",
        zh: "未在片头/片尾检测到可裁剪的静止或静音片段"
    },
    "trim.toast_applied" => {
        ja: "自動トリムを適用しました（{0}s – {1}s）",
        en: "Applied auto-trim ({0}s – {1}s)",
        zh: "已应用自动裁剪（{0}s – {1}s）"
    },
    "trim.toast_reset" => {
        ja: "トリム範囲を解除しました",
        en: "Trim range reset to full duration",
        zh: "已重置裁剪范围为完整时长"
    },

    // Running / Done / Overshoot / Error
    "running.probing" => {
        ja: "メディア解析中... · {0}",
        en: "Probing media... · {0}",
        zh: "正在解析媒体... · {0}"
    },
    "running.starting" => {
        ja: "エンコーダを起動中...",
        en: "Starting encoder...",
        zh: "正在启动编码器..."
    },
    "running.telemetry" => {
        ja: "{0}   ·   速度 {1}   ·   残り {2}",
        en: "{0}   ·   Speed {1}   ·   ETA {2}",
        zh: "{0}   ·   速度 {1}   ·   剩余 {2}"
    },
    "running.cancel" => {
        ja: "キャンセル",
        en: "Cancel",
        zh: "取消"
    },
    "running.cancelling" => {
        ja: "キャンセル中...",
        en: "Cancelling...",
        zh: "正在取消..."
    },
    "done.saved" => {
        ja: "{0}% 削減 · {1}秒で完了",
        en: "Saved {0}% in {1}s",
        zh: "已减少 {0}% · 耗时 {1} 秒"
    },
    "done.trimmed_saved" => {
        ja: "トリム圧縮完了 · {0}秒",
        en: "Trimmed & compressed in {0}s",
        zh: "裁剪压缩完成 · 耗时 {0} 秒"
    },
    "done.copy_file" => {
        ja: "ファイルをコピー",
        en: "Copy File",
        zh: "复制文件"
    },
    "done.copy_n_files" => {
        ja: "{0} ファイルをコピー",
        en: "Copy {0} Files",
        zh: "复制 {0} 个文件"
    },
    "done.copied" => {
        ja: "コピー済み!",
        en: "Copied!",
        zh: "已复制!"
    },
    "done.show_folder" => {
        ja: "フォルダを開く",
        en: "Show in Folder",
        zh: "打开文件夹"
    },
    "done.rerun" => {
        ja: "{0} で再圧縮",
        en: "Re-run {0}",
        zh: "以 {0} 重新压缩"
    },
    "done.another" => {
        ja: "別の動画を圧縮",
        en: "Another",
        zh: "处理其他视频"
    },
    "done.batch_saved" => {
        ja: "{0}% 削減 · {1} 件を {2}秒で完了",
        en: "Saved {0}% · {1} file(s) in {2}s",
        zh: "已减少 {0}% · {1} 个文件耗时 {2} 秒"
    },
    "done.batch_failed" => {
        ja: "一括処理終了（{0} 件エラー）",
        en: "Batch finished with {0} failure(s)",
        zh: "批处理完成（{0} 个失败）"
    },
    "done.batch_compact" => {
        ja: "すべてのファイルは既に最小サイズです",
        en: "All files already compact",
        zh: "所有文件均已足够紧凑"
    },
    "done.batch_count" => {
        ja: "{0} 本の動画を処理しました",
        en: "{0} videos processed",
        zh: "已处理 {0} 个视频"
    },
    "overshoot.badge" => {
        ja: "既に最小サイズ — 元ファイルを保持",
        en: "Already Compact — Original Kept",
        zh: "已足够紧凑 — 保留原文件"
    },
    "overshoot.detail" => {
        ja: "圧縮後 ({0}) が元ファイル ({1}) より小さくならなかったため一時ファイルを破棄しました。",
        en: "Compressed output ({0}) was not smaller than original ({1}), so the temporary file was discarded.",
        zh: "压缩结果 ({0}) 未小于原文件 ({1})，已自动丢弃临时文件。"
    },
    "overshoot.try_preset" => {
        ja: "{0} を試す",
        en: "Try {0}",
        zh: "尝试 {0}"
    },
    "error.badge" => {
        ja: "圧縮エラー",
        en: "Compression Failed",
        zh: "压缩失败"
    },
    "error.retry" => {
        ja: "再試行",
        en: "Retry",
        zh: "重试"
    },
    "error.back" => {
        ja: "戻る",
        en: "Back",
        zh: "返回"
    },

    // Setup FFmpeg
    "setup.title" => {
        ja: "FFmpeg のセットアップが必要です",
        en: "FFmpeg Setup Required",
        zh: "需要配置 FFmpeg"
    },
    "setup.desc" => {
        ja: "SlimVid (MIT) は FFmpeg を同梱していません。初回のみ自動ダウンロードするか既存フォルダを指定してください。",
        en: "SlimVid (MIT) does not bundle FFmpeg. Download the essentials build once or point to an existing install.",
        zh: "SlimVid (MIT) 不内置 FFmpeg。请一键下载精简版或指定已安装的目录。"
    },
    "setup.download" => {
        ja: "FFmpeg をダウンロード",
        en: "Download FFmpeg",
        zh: "下载 FFmpeg"
    },
    "setup.locate" => {
        ja: "フォルダを指定...",
        en: "Locate Folder...",
        zh: "指定目录..."
    },

    // Command Palette
    "palette.placeholder" => {
        ja: "コマンドを検索... (例: Discord, 3秒, トリム, 送る, Dark)",
        en: "Search commands... (e.g. Discord, 3s preview, trim, SendTo, Dark)",
        zh: "搜索命令... (如 Discord, 3秒试压, 裁剪, 发送到, 深色)"
    },
    "palette.empty" => {
        ja: "一致するコマンドが見つかりません",
        en: "No matching commands",
        zh: "未找到匹配的命令"
    },
    "palette.hint_navigate" => {
        ja: "↑↓ 移動",
        en: "↑↓ Navigate",
        zh: "↑↓ 选择"
    },
    "palette.hint_run" => {
        ja: "Enter 実行",
        en: "Enter Run",
        zh: "Enter 执行"
    },
    "palette.hint_close" => {
        ja: "Esc 閉じる",
        en: "Esc Close",
        zh: "Esc 关闭"
    },
    "palette.cmd.open" => {
        ja: "動画ファイルを開く",
        en: "Open Video File...",
        zh: "打开视频文件..."
    },
    "palette.cmd.open_sub" => {
        ja: "ローカル動画を選択して読み込み",
        en: "Browse and load local video(s)",
        zh: "浏览并加载本地视频"
    },
    "palette.cmd.sample" => {
        ja: "サンプル動画で試す",
        en: "Try Sample Video",
        zh: "使用示例视频体验"
    },
    "palette.cmd.sample_sub" => {
        ja: "6秒テスト動画（静止＋カラーパターン）を生成して即読込",
        en: "Generate & load 6s demo clip (still intro/outro + motion)",
        zh: "生成并加载 6 秒测试视频（静止片头片尾 + 动态画面）"
    },
    "palette.cmd.preset_balanced" => {
        ja: "プリセット: バランス (高画質)",
        en: "Preset: Balanced (High Quality)",
        zh: "预设: 均衡画质"
    },
    "palette.cmd.preset_discord" => {
        ja: "プリセット: Discord 10MB (安全枠 9.5 MB)",
        en: "Preset: Discord 10MB (9.5 MB safe cap)",
        zh: "预设: Discord 10MB (安全上限 9.5 MB)"
    },
    "palette.cmd.preset_blog" => {
        ja: "プリセット: ブログ 2MB (720p · 1.9 MB)",
        en: "Preset: Blog 2MB (720p · 1.9 MB)",
        zh: "预设: 博客 2MB (720p · 1.9 MB)"
    },
    "palette.cmd.preset_xsns" => {
        ja: "プリセット: X / SNS (15 MB)",
        en: "Preset: X / SNS (15 MB)",
        zh: "预设: X / 社交平台 (15 MB)"
    },
    "palette.cmd.preset_custom" => {
        ja: "プリセット: カスタム目標容量 (MB)",
        en: "Preset: Custom Target Size (MB)",
        zh: "预设: 自定义目标大小 (MB)"
    },
    "palette.cmd.trial_preview" => {
        ja: "3秒ライブ試し圧縮＆前後比較を実行",
        en: "Run 3s Live Trial Preview & Split Compare",
        zh: "执行 3 秒实时试压与前后画质对比"
    },
    "palette.cmd.detect_trim" => {
        ja: "冒頭/末尾の静止・無音を自動検出",
        en: "Detect Intro/Outro Still & Silence",
        zh: "自动检测片头/片尾静止与静音"
    },
    "palette.cmd.apply_trim" => {
        ja: "自動トリム提案を適用 / 解除",
        en: "Apply / Reset Auto-Trim Suggestion",
        zh: "应用 / 重置自动裁剪建议"
    },
    "palette.cmd.compress" => {
        ja: "圧縮を開始",
        en: "Start Compression",
        zh: "开始压缩"
    },
    "palette.cmd.theme" => {
        ja: "テーマ切替 (Dark / Light)",
        en: "Toggle Theme (Dark / Light)",
        zh: "切换主题 (深色 / 浅色)"
    },
    "palette.cmd.lang" => {
        ja: "表示言語を切替 (JA / EN / 简体中文)",
        en: "Switch Language (JA / EN / 简体中文)",
        zh: "切换语言 (JA / EN / 简体中文)"
    },
    "palette.cmd.sendto_reg" => {
        ja: "エクスプローラー「送る」に登録 (SendTo)",
        en: "Register in Explorer 'Send to' (SendTo)",
        zh: "注册到资源管理器「发送到」(SendTo)"
    },
    "palette.cmd.sendto_unreg" => {
        ja: "エクスプローラー「送る」から解除 (SendTo)",
        en: "Remove from Explorer 'Send to' (SendTo)",
        zh: "从资源管理器「发送到」移除 (SendTo)"
    },
    "palette.cmd.update" => {
        ja: "アップデートを確認",
        en: "Check for Updates",
        zh: "检查更新"
    },
    "palette.cmd.reset" => {
        ja: "読み込み動画をクリアして初期画面へ戻る",
        en: "Clear Video & Return to Start",
        zh: "清空视频并返回初始界面"
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_keys_are_non_empty_in_all_supported_languages() {
        for &lang in &AppLanguage::CONCRETE {
            let loc = Localizer::new(lang);
            for &key in ALL_KEYS {
                let val = loc.get(key);
                assert!(
                    !val.trim().is_empty(),
                    "missing or empty translation for key '{key}' in {lang:?}"
                );
            }
        }
    }

    #[test]
    fn locale_resolution_and_cycle_work() {
        assert_eq!(resolve_locale_name("ja-JP"), AppLanguage::Japanese);
        assert_eq!(resolve_locale_name("zh-CN"), AppLanguage::ChineseSimplified);
        assert_eq!(resolve_locale_name("en-US"), AppLanguage::English);
        assert_eq!(resolve_locale_name(""), AppLanguage::English);

        assert_eq!(AppLanguage::Japanese.cycle_next(), AppLanguage::English);
        assert_eq!(
            AppLanguage::English.cycle_next(),
            AppLanguage::ChineseSimplified
        );
        assert_eq!(
            AppLanguage::ChineseSimplified.cycle_next(),
            AppLanguage::Japanese
        );
    }
}
