use gpui::{
    App, Context, CursorStyle, Entity, Focusable, KeyBinding, MouseButton, ScrollHandle, Window,
    actions, div, prelude::*, px,
};

use crate::ui::text_input::TextInput;
use crate::ui::theme::Theme;

actions!(
    deku_command_palette,
    [PaletteSelectPrev, PaletteSelectNext]
);

/// Registers Up/Down keyboard navigation bindings for the command palette overlay.
pub fn register_key_bindings(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", PaletteSelectPrev, Some("CommandPalette")),
        KeyBinding::new("down", PaletteSelectNext, Some("CommandPalette")),
    ]);
}

/// A single executable command entry shown in the `Ctrl+K` Command Palette.
#[derive(Debug, Clone)]
pub struct PaletteItem<A: Clone + 'static> {
    pub action: A,
    pub title: String,
    pub subtitle: Option<String>,
    pub shortcut: Option<&'static str>,
    /// Space-separated search keywords (Japanese + English + Chinese aliases) matched case-insensitively.
    pub keywords: String,
    pub enabled: bool,
}

/// Localized static chrome strings for the command palette overlay.
#[derive(Debug, Clone)]
pub struct PaletteLabels {
    pub empty_message: String,
    pub hint_navigate: String,
    pub hint_run: String,
    pub hint_close: String,
}

/// Reusable state owned by the host application view.
pub struct CommandPaletteState {
    pub open: bool,
    pub selected_index: usize,
    pub input: Entity<TextInput>,
    pub scroll_handle: ScrollHandle,
}

impl CommandPaletteState {
    pub fn new(
        placeholder: impl Into<gpui::SharedString>,
        theme: Theme,
        cx: &mut App,
    ) -> Self {
        let input = cx.new(|cx| {
            TextInput::new(
                "command-palette-input",
                placeholder,
                "",
                32.0,
                theme,
                cx,
            )
        });
        Self {
            open: false,
            selected_index: 0,
            input,
            scroll_handle: ScrollHandle::new(),
        }
    }

    pub fn open(&mut self, window: &mut Window, cx: &mut App) {
        self.open = true;
        self.selected_index = 0;
        self.scroll_handle.scroll_to_item(0);
        self.input.update(cx, |inp, cx| inp.set_text_silent("", cx));
        let fh = self.input.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
    }

    pub fn close(&mut self, return_focus: &gpui::FocusHandle, window: &mut Window, cx: &mut App) {
        self.open = false;
        self.selected_index = 0;
        window.focus(return_focus, cx);
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut App) {
        self.input.update(cx, |inp, cx| inp.set_theme(theme, cx));
    }

    pub fn set_placeholder(&mut self, placeholder: impl Into<gpui::SharedString>, cx: &mut App) {
        self.input
            .update(cx, |inp, cx| inp.set_placeholder(placeholder, cx));
    }

    pub fn query<'a>(&self, cx: &'a App) -> &'a str {
        self.input.read(cx).text()
    }

    pub fn move_selection(&mut self, delta: isize, result_len: usize) {
        if result_len == 0 {
            self.selected_index = 0;
            return;
        }
        let cur = self.selected_index.min(result_len - 1) as isize;
        let next = (cur + delta).rem_euclid(result_len as isize) as usize;
        self.selected_index = next;
        self.scroll_handle.scroll_to_item(next);
    }
}

/// Case-insensitive multi-token filter over title, subtitle, keywords, and shortcut.
/// Prefix matches on title rank above substring matches on title, which rank above keyword matches.
pub fn filter_items<A: Clone + 'static>(items: &[PaletteItem<A>], query: &str) -> Vec<usize> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|s| !s.is_empty())
        .collect();

    if tokens.is_empty() {
        return (0..items.len()).collect();
    }

    let mut scored: Vec<(u8, usize)> = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let title_lc = item.title.to_lowercase();
        let sub_lc = item
            .subtitle
            .as_deref()
            .map(str::to_lowercase)
            .unwrap_or_default();
        let kw_lc = item.keywords.to_lowercase();
        let sc_lc = item.shortcut.map(str::to_lowercase).unwrap_or_default();

        let all_match = tokens.iter().all(|tok| {
            title_lc.contains(tok.as_str())
                || sub_lc.contains(tok.as_str())
                || kw_lc.contains(tok.as_str())
                || sc_lc.contains(tok.as_str())
        });
        if !all_match {
            continue;
        }

        let first_tok = &tokens[0];
        let rank = if title_lc.starts_with(first_tok.as_str()) {
            0
        } else if title_lc.contains(first_tok.as_str()) {
            1
        } else if kw_lc.contains(first_tok.as_str()) {
            2
        } else {
            3
        };
        scored.push((rank, idx));
    }

    scored.sort_by_key(|&(rank, idx)| (rank, idx));
    scored.into_iter().map(|(_, idx)| idx).collect()
}

/// Renders the `.occlude()` GPUI 0.3.0 command palette modal overlay.
#[allow(clippy::too_many_arguments)]
pub fn render_command_palette<V, A>(
    palette: &CommandPaletteState,
    items: &[PaletteItem<A>],
    theme: Theme,
    labels: PaletteLabels,
    on_close: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    on_select_prev: impl Fn(&mut V, &PaletteSelectPrev, &mut Window, &mut Context<V>) + 'static,
    on_select_next: impl Fn(&mut V, &PaletteSelectNext, &mut Window, &mut Context<V>) + 'static,
    on_hover_idx: impl Fn(&mut V, usize, &mut Context<V>) + Copy + 'static,
    on_execute: impl Fn(&mut V, A, &mut Window, &mut Context<V>) + Copy + 'static,
    cx: &mut Context<V>,
) -> Option<gpui::AnyElement>
where
    V: 'static,
    A: Clone + 'static,
{
    if !palette.open {
        return None;
    }

    let t = theme;
    let query = palette.query(cx);
    let filtered = filter_items(items, query);
    let selected_pos = if filtered.is_empty() {
        0
    } else {
        palette.selected_index.min(filtered.len() - 1)
    };
    let input_entity = palette.input.clone();
    let input_focus = palette.input.read(cx).focus_handle(cx);
    let scroll_handle = palette.scroll_handle.clone();
    let backdrop_scrim: gpui::Hsla = if t.is_dark {
        gpui::rgba(0x0000009e).into()
    } else {
        gpui::rgba(0x0f172a94).into()
    };

    Some(
        div()
            .id("command-palette-backdrop")
            .key_context("CommandPalette")
            .absolute()
            .inset_0()
            .occlude()
            .bg(backdrop_scrim)
            .flex()
            .items_start()
            .justify_center()
            .pt(px(58.0))
            .px(px(16.0))
            .on_action(cx.listener(on_select_prev))
            .on_action(cx.listener(on_select_next))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    on_close(this, window, cx);
                }),
            )
            .child(
                div()
                    .id("command-palette-card")
                    .w(px(520.0))
                    .max_w_full()
                    .max_h(px(440.0))
                    .rounded(px(10.0))
                    .bg(t.card_bg)
                    .border_1()
                    .border_color(t.border_subtle)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        window.focus(&input_focus, cx);
                    })
                    .child(
                        div()
                            .w_full()
                            .px(px(12.0))
                            .py(px(10.0))
                            .bg(t.bar_bg)
                            .border_b_1()
                            .border_color(t.border)
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(t.accent_soft)
                                    .border_1()
                                    .border_color(t.accent_border)
                                    .text_size(px(11.0))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(t.accent)
                                    .child(">"),
                            )
                            .child(div().flex_1().min_w_0().child(input_entity))
                            .child(keycap("Esc", t)),
                    )
                    // .id() MUST precede .overflow_y_scroll() in GPUI 0.3.0
                    .child(
                        div()
                            .id("command-palette-list")
                            .flex_1()
                            .min_h(px(180.0))
                            .max_h(px(330.0))
                            .overflow_y_scroll()
                            .track_scroll(&scroll_handle)
                            .p(px(6.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .when(filtered.is_empty(), |el| {
                                el.child(
                                    div()
                                        .w_full()
                                        .py(px(24.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(12.0))
                                        .text_color(t.text_muted)
                                        .child(labels.empty_message.clone()),
                                )
                            })
                            .children(filtered.into_iter().enumerate().map(|(pos, item_idx)| {
                                let item = &items[item_idx];
                                let is_sel = pos == selected_pos;
                                let enabled = item.enabled;
                                let action = item.action.clone();
                                let title = item.title.clone();
                                let subtitle = item.subtitle.clone();
                                let shortcut = item.shortcut;

                                div()
                                    .id(("cmd-pal-row", item_idx))
                                    .w_full()
                                    .px(px(10.0))
                                    .py(px(7.0))
                                    .rounded(px(6.0))
                                    .bg(if is_sel {
                                        t.card_selected_bg
                                    } else {
                                        gpui::transparent_black()
                                    })
                                    .border_1()
                                    .border_color(if is_sel {
                                        t.accent_border
                                    } else {
                                        gpui::transparent_black()
                                    })
                                    .when(enabled, |el| {
                                        el.cursor(CursorStyle::PointingHand)
                                            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                                if *hovered {
                                                    on_hover_idx(this, pos, cx);
                                                }
                                            }))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                on_execute(this, action.clone(), window, cx);
                                            }))
                                    })
                                    .when(!enabled, |el| el.opacity(0.45))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap(px(1.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(if is_sel {
                                                        gpui::FontWeight::SEMIBOLD
                                                    } else {
                                                        gpui::FontWeight::MEDIUM
                                                    })
                                                    .text_color(t.text_primary)
                                                    .truncate()
                                                    .child(title),
                                            )
                                            .when_some(subtitle, |el, sub| {
                                                el.child(
                                                    div()
                                                        .text_size(px(10.5))
                                                        .text_color(t.text_muted)
                                                        .truncate()
                                                        .child(sub),
                                                )
                                            }),
                                    )
                                    .when_some(shortcut, |el, sc| el.child(keycap(sc, t)))
                            })),
                    )
                    .child(
                        div()
                            .w_full()
                            .px(px(12.0))
                            .py(px(6.0))
                            .bg(t.bar_bg)
                            .border_t_1()
                            .border_color(t.border)
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_size(px(10.5))
                            .text_color(t.text_muted)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(labels.hint_navigate)
                                    .child(labels.hint_run),
                            )
                            .child(labels.hint_close),
                    ),
            )
            .into_any_element(),
    )
}

/// Compact reusable shortcut keycap pill (shared by command palette & empty-state onboarding).
pub fn keycap(label: &str, t: Theme) -> impl IntoElement {
    let text = label.to_string();
    div()
        .flex_shrink_0()
        .px(px(6.0))
        .py(px(2.0))
        .rounded(px(4.0))
        .bg(t.bar_bg)
        .border_1()
        .border_color(t.border_subtle)
        .text_size(px(10.5))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(t.text_secondary)
        .child(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demo_items() -> Vec<PaletteItem<&'static str>> {
        vec![
            PaletteItem {
                action: "open",
                title: "動画ファイルを開く".into(),
                subtitle: Some("ローカル動画を選択して読み込み".into()),
                shortcut: Some("Ctrl+O"),
                keywords: "open file video 動画 開く".into(),
                enabled: true,
            },
            PaletteItem {
                action: "sample",
                title: "サンプル動画で試す".into(),
                subtitle: Some("6秒テスト動画を生成して即読込".into()),
                shortcut: None,
                keywords: "sample demo try サンプル 試す".into(),
                enabled: true,
            },
            PaletteItem {
                action: "discord",
                title: "プリセット: Discord 10MB (安全枠 9.5 MB)".into(),
                subtitle: None,
                shortcut: None,
                keywords: "preset discord 10mb target プリセット".into(),
                enabled: true,
            },
            PaletteItem {
                action: "trial",
                title: "3秒ライブ試し圧縮＆前後比較を実行".into(),
                subtitle: None,
                shortcut: None,
                keywords: "3s preview trial split compare 試し圧縮 比較".into(),
                enabled: true,
            },
            PaletteItem {
                action: "sendto",
                title: "エクスプローラー「送る」に登録 (SendTo)".into(),
                subtitle: None,
                shortcut: None,
                keywords: "sendto explorer shell 送る 登録".into(),
                enabled: true,
            },
        ]
    }

    #[test]
    fn empty_query_returns_all_in_order() {
        let items = demo_items();
        assert_eq!(filter_items(&items, ""), vec![0, 1, 2, 3, 4]);
        assert_eq!(filter_items(&items, "   "), vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn matches_japanese_and_english_queries_and_shortcuts() {
        let items = demo_items();
        assert_eq!(filter_items(&items, "サンプル"), vec![1]);
        assert_eq!(filter_items(&items, "sample"), vec![1]);
        assert_eq!(filter_items(&items, "discord 10mb"), vec![2]);
        assert_eq!(filter_items(&items, "split compare"), vec![3]);
        assert_eq!(filter_items(&items, "送る"), vec![4]);
        assert_eq!(filter_items(&items, "ctrl+o"), vec![0]);
        assert!(filter_items(&items, "nonexistent_xyz").is_empty());
    }
}
