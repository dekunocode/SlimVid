use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    Bounds, ContentMask, Corners, CursorStyle, Image, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, SharedString, canvas, div, fill, point, prelude::*, px, quad, rgb, rgba,
    size,
};

use crate::ui::theme::Theme;

/// Interactive before/after split preview canvas state (zero extra crates).
pub struct SplitPreviewState {
    pub split_ratio: f32,
    pub dragging: bool,
    pub last_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl Default for SplitPreviewState {
    fn default() -> Self {
        Self {
            split_ratio: 0.5,
            dragging: false,
            last_bounds: Rc::new(Cell::new(None)),
        }
    }
}

impl SplitPreviewState {
    pub fn update_from_x(&mut self, mouse_x: Pixels) {
        if let Some(bounds) = self.last_bounds.get() {
            let w = f32::from(bounds.size.width).max(1.0);
            self.split_ratio =
                ((f32::from(mouse_x) - f32::from(bounds.origin.x)) / w).clamp(0.05, 0.95);
        }
    }
}

fn fit_rect(container: Bounds<Pixels>, img_w: u32, img_h: u32) -> Bounds<Pixels> {
    let cw = f32::from(container.size.width).max(1.0);
    let ch = f32::from(container.size.height).max(1.0);
    let iw = (img_w.max(1)) as f32;
    let ih = (img_h.max(1)) as f32;
    let scale = (cw / iw).min(ch / ih);
    let dw = iw * scale;
    let dh = ih * scale;
    let ox = f32::from(container.origin.x) + (cw - dw) * 0.5;
    let oy = f32::from(container.origin.y) + (ch - dh) * 0.5;
    Bounds::new(point(px(ox), px(oy)), size(px(dw), px(dh)))
}

#[allow(clippy::too_many_arguments)]
pub fn render_split_preview<V: 'static>(
    before: Option<Arc<Image>>,
    after: Option<Arc<Image>>,
    aspect_size: (u32, u32),
    split_ratio: f32,
    before_label: SharedString,
    after_label: SharedString,
    placeholder_text: SharedString,
    bounds_slot: Rc<Cell<Option<Bounds<Pixels>>>>,
    theme: Theme,
    on_down: impl Fn(&mut V, &MouseDownEvent, &mut gpui::Window, &mut gpui::Context<V>) + 'static,
    on_move: impl Fn(&mut V, &MouseMoveEvent, &mut gpui::Window, &mut gpui::Context<V>) + 'static,
    on_up: impl Fn(&mut V, &MouseUpEvent, &mut gpui::Window, &mut gpui::Context<V>) + Copy + 'static,
    cx: &mut gpui::Context<V>,
) -> impl IntoElement {
    let has_split = before.is_some() && after.is_some();
    let has_any = before.is_some();
    let bounds_prepaint = Rc::clone(&bounds_slot);
    let accent = theme.accent;
    let backdrop = if theme.is_dark {
        rgb(0x0b0e14)
    } else {
        rgb(0x1e293b)
    };

    div()
        .id("split-preview-canvas")
        .relative()
        .w_full()
        .flex_1()
        .min_h(px(110.0))
        .rounded(px(8.0))
        .bg(backdrop)
        .border_1()
        .border_color(theme.border)
        .overflow_hidden()
        .when(has_split, |el| {
            el.cursor(CursorStyle::ResizeLeftRight)
                .on_mouse_down(MouseButton::Left, cx.listener(on_down))
                .on_mouse_move(cx.listener(on_move))
                .on_mouse_up(MouseButton::Left, cx.listener(on_up))
                .on_mouse_up_out(MouseButton::Left, cx.listener(on_up))
        })
        .child(
            canvas(
                move |bounds, _window, _cx| {
                    bounds_prepaint.set(Some(bounds));
                },
                move |bounds, (), window, cx| {
                    window.with_content_mask(Some(ContentMask { bounds }), |window| {
                        window.paint_quad(fill(bounds, backdrop));

                        let before_render = before
                            .as_ref()
                            .and_then(|img| Arc::clone(img).use_render_image(window, cx));
                        let after_render = after
                            .as_ref()
                            .and_then(|img| Arc::clone(img).use_render_image(window, cx));

                        let Some(b_img) = before_render else {
                            return;
                        };
                        let dest = fit_rect(bounds, aspect_size.0, aspect_size.1);

                        if let Some(a_img) = after_render {
                            let split_x = f32::from(bounds.origin.x)
                                + f32::from(bounds.size.width) * split_ratio.clamp(0.05, 0.95);
                            let left_w = (split_x - f32::from(bounds.origin.x)).max(0.0);
                            let right_w = (f32::from(bounds.right()) - split_x).max(0.0);

                            // Left: Original
                            let left_mask = Bounds::new(
                                bounds.origin,
                                size(px(left_w), bounds.size.height),
                            );
                            window.with_content_mask(
                                Some(ContentMask { bounds: left_mask }),
                                |window| {
                                    let _ = window.paint_image(
                                        bounds,
                                        dest,
                                        Corners::default(),
                                        Arc::clone(&b_img),
                                        0,
                                        false,
                                    );
                                },
                            );

                            // Right: Compressed (3s trial)
                            let right_mask = Bounds::new(
                                point(px(split_x), bounds.origin.y),
                                size(px(right_w), bounds.size.height),
                            );
                            window.with_content_mask(
                                Some(ContentMask { bounds: right_mask }),
                                |window| {
                                    let _ = window.paint_image(
                                        bounds,
                                        dest,
                                        Corners::default(),
                                        a_img,
                                        0,
                                        false,
                                    );
                                },
                            );

                            // Vertical divider line + center handle pill
                            let line_bounds = Bounds::new(
                                point(px(split_x - 1.0), bounds.origin.y),
                                size(px(2.0), bounds.size.height),
                            );
                            window.paint_quad(fill(line_bounds, rgba(0xffffffdd)));

                            let handle_h = 30.0f32;
                            let handle_w = 18.0f32;
                            let mid_y = f32::from(bounds.origin.y)
                                + f32::from(bounds.size.height) * 0.5;
                            let handle_bounds = Bounds::new(
                                point(px(split_x - handle_w * 0.5), px(mid_y - handle_h * 0.5)),
                                size(px(handle_w), px(handle_h)),
                            );
                            window.paint_quad(quad(
                                handle_bounds,
                                Corners::all(px(9.0)),
                                accent,
                                gpui::Edges::all(px(1.5)),
                                rgb(0xffffff),
                                gpui::BorderStyle::Solid,
                            ));
                        } else {
                            let _ = window.paint_image(
                                bounds,
                                dest,
                                Corners::default(),
                                b_img,
                                0,
                                false,
                            );
                        }
                    });
                },
            )
            .size_full(),
        )
        .when(has_split, |el| {
            el.child(
                div()
                    .absolute()
                    .top(px(8.0))
                    .left(px(8.0))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(999.0))
                    .bg(rgba(0x090d14cc))
                    .border_1()
                    .border_color(rgba(0xffffff33))
                    .text_size(px(10.5))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(0xf8fafc))
                    .child(before_label),
            )
            .child(
                div()
                    .absolute()
                    .top(px(8.0))
                    .right(px(8.0))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(999.0))
                    .bg(rgba(0x0284c7dd))
                    .border_1()
                    .border_color(rgba(0xffffff44))
                    .text_size(px(10.5))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(0xffffff))
                    .child(after_label),
            )
        })
        .when(!has_any, |el| {
            el.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px(px(18.0))
                    .text_center()
                    .text_size(px(11.5))
                    .text_color(rgb(0x94a3b8))
                    .child(placeholder_text),
            )
        })
}
