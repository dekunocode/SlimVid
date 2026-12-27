#![cfg_attr(not(test), windows_subsystem = "windows")]

mod core;
mod i18n;
mod sendto;
mod settings;
mod ui;
#[cfg(not(feature = "offline"))]
mod updater;
mod win32;

use std::path::PathBuf;

use gpui::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_platform::application;

use crate::settings::{
    DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH,
    load_settings,
};
use crate::ui::command_palette;
use crate::ui::main_view::{MainView, register_key_bindings};
use crate::ui::text_input;

fn main() {
    #[cfg(not(feature = "offline"))]
    updater::cleanup_old_binary();
    let initial_settings = load_settings();
    let initial_paths: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();

    application().run(move |cx: &mut App| {
        text_input::register_key_bindings(cx);
        command_palette::register_key_bindings(cx);
        register_key_bindings(cx);

        let window_bounds = WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(DEFAULT_WINDOW_WIDTH), px(DEFAULT_WINDOW_HEIGHT)),
            cx,
        ));

        cx.open_window(
            WindowOptions {
                window_bounds: Some(window_bounds),
                window_min_size: Some(size(px(MIN_WINDOW_WIDTH), px(MIN_WINDOW_HEIGHT))),
                titlebar: Some(TitlebarOptions {
                    title: Some("SlimVid".into()),
                    ..Default::default()
                }),
                is_resizable: true,
                is_minimizable: true,
                ..Default::default()
            },
            move |window, cx| {
                let view =
                    cx.new(|cx| MainView::new(window, cx, initial_settings, initial_paths));
                let view_for_close = view.clone();
                window.on_window_should_close(cx, move |_window, cx| {
                    view_for_close.update(cx, |v, _| {
                        v.shutdown();
                    });
                    true
                });
                view
            },
        )
        .detach_and_log_err(cx);

        cx.activate(true);
    });
}
