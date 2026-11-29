use std::sync::{Arc, Mutex};

use gpui::{div, prelude::*, px, rgb, AnyElement, ClickEvent, Context, MouseButton};

use crate::app::CropPreview;
use crate::model::*;

pub(crate) fn tab(
    cx: &mut Context<CropPreview>,
    label: &'static str,
    tool: Tool,
    active: Tool,
) -> AnyElement {
    let selected = tool == active;
    let mut tab = div()
        .id(label)
        .relative()
        .h_full()
        .px_4()
        .flex()
        .items_center()
        .text_sm()
        .text_color(if selected { rgb(TEXT) } else { rgb(MUTED) })
        .cursor_pointer()
        .hover(|s| s.text_color(rgb(0xffffff)))
        .child(label);
    if selected {
        tab = tab.child(
            div()
                .absolute()
                .left(px(0.0))
                .right(px(0.0))
                .bottom(px(0.0))
                .h(px(2.0))
                .bg(rgb(ACCENT)),
        );
    }
    tab.on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
        this.active_tool = tool;
        cx.notify();
    }))
    .into_any_element()
}

pub(crate) fn panel() -> gpui::Div {
    div()
        .p_2()
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(BORDER))
        .rounded_md()
}

pub(crate) fn section_label(label: &str) -> impl gpui::IntoElement {
    div()
        .text_xs()
        .text_color(rgb(MUTED))
        .child(label.to_string())
}

pub(crate) fn stat_row(label: &str, value: String) -> impl gpui::IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .py_1()
        .border_b_1()
        .border_color(rgb(0x23272d))
        .child(
            div()
                .text_xs()
                .text_color(rgb(MUTED))
                .child(label.to_string()),
        )
        .child(div().text_sm().text_color(rgb(TEXT)).child(value))
}

pub(crate) fn shadow(
    _cx: f32,
    _cy: f32,
    _cw: f32,
    _ch: f32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> impl gpui::IntoElement {
    div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(w.max(0.0)))
        .h(px(h.max(0.0)))
        .bg(gpui::rgba(0x00000099))
}

pub(crate) fn button(
    cx: &mut Context<CropPreview>,
    label: &'static str,
    id: &'static str,
    action: fn(&mut CropPreview, &ClickEvent),
) -> impl gpui::IntoElement {
    button_cx(cx, label, id, move |this, event, _cx| action(this, event))
}

/// Same as [`button`], but the action also gets the context so it can spawn
/// background work (no blocking calls inside a click handler).
pub(crate) fn button_cx(
    cx: &mut Context<CropPreview>,
    label: &'static str,
    id: &'static str,
    action: impl Fn(&mut CropPreview, &ClickEvent, &mut Context<CropPreview>) + 'static,
) -> impl gpui::IntoElement {
    div()
        .id(id)
        .px_3()
        .py_1()
        .bg(rgb(PANEL_ALT))
        .border_1()
        .border_color(rgb(BORDER))
        .text_color(rgb(TEXT))
        .rounded_sm()
        .cursor_pointer()
        .hover(|s| {
            s.bg(rgb(0x262b32))
                .border_color(rgb(ACCENT))
                .text_color(rgb(0xffffff))
        })
        .child(label)
        .on_click(cx.listener(move |this, event, _window, cx| {
            action(this, event, cx);
            cx.notify();
        }))
}

pub(crate) fn step_button(
    cx: &mut Context<CropPreview>,
    label: &'static str,
    id: &'static str,
    action: fn(&mut CropPreview),
) -> impl gpui::IntoElement {
    div()
        .id(id)
        .px_3()
        .py_1()
        .bg(rgb(PANEL_ALT))
        .border_1()
        .border_color(rgb(BORDER))
        .text_color(rgb(TEXT))
        .rounded_sm()
        .cursor_pointer()
        .hover(|s| {
            s.bg(rgb(0x262b32))
                .border_color(rgb(ACCENT))
                .text_color(rgb(0xffffff))
        })
        .child(label)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event, _window, cx| {
                action(this);
                cx.notify();
            }),
        )
}

pub(crate) fn handle(
    cx: &mut Context<CropPreview>,
    name: &'static str,
    x: f32,
    y: f32,
    mode: DragMode,
) -> impl gpui::IntoElement {
    div()
        .id(name)
        .absolute()
        .left(px(x - 5.0))
        .top(px(y - 5.0))
        .w(px(10.0))
        .h(px(10.0))
        .bg(gpui::white())
        .border_1()
        .border_color(gpui::black())
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &gpui::MouseDownEvent, _window, cx| {
                let (mx, my) = (f32::from(event.position.x), f32::from(event.position.y));
                this.begin_drag(mode, mx, my, cx);
                cx.notify();
            }),
        )
}

pub(crate) fn marker(x: f32, color: gpui::Hsla) -> impl gpui::IntoElement {
    div()
        .absolute()
        .left(px(x))
        .top(px(0.0))
        .w(px(2.0))
        .h(px(30.0))
        .bg(color)
}

pub(crate) fn playhead(x: f32) -> impl gpui::IntoElement {
    div()
        .absolute()
        .left(px(x - 1.0))
        .top(px(0.0))
        .w(px(2.0))
        .h(px(44.0))
        .bg(rgb(ACCENT))
}

pub(crate) fn trim_handle(
    cx: &mut Context<CropPreview>,
    id: &'static str,
    x: f32,
    color: gpui::Hsla,
    mode: DragMode,
) -> impl gpui::IntoElement {
    div()
        .id(id)
        .absolute()
        .left(px(x - 4.0))
        .top(px(9.0))
        .w(px(8.0))
        .h(px(26.0))
        .bg(color)
        .border_1()
        .border_color(rgb(0xffffff))
        .rounded_sm()
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &gpui::MouseDownEvent, _window, cx| {
                let (mx, my) = (f32::from(event.position.x), f32::from(event.position.y));
                this.begin_drag(mode, mx, my, cx);
                cx.notify();
            }),
        )
}

pub(crate) fn progress_bar(export: Arc<Mutex<ExportState>>) -> impl gpui::IntoElement {
    let (progress, status) = {
        let e = export.lock().unwrap();
        let status = if e.status.trim().is_empty() {
            "Idle".to_string()
        } else {
            e.status.clone()
        };
        (e.progress, status)
    };
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .w_full()
                .h(px(6.0))
                .bg(rgb(0x2c3036))
                .rounded_sm()
                .overflow_hidden()
                .child(div().h(px(6.0)).w(gpui::relative(progress)).bg(rgb(ACCENT))),
        )
        .child(div().text_xs().text_color(rgb(MUTED)).child(status))
}
