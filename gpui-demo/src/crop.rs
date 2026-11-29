use gpui::{div, img, prelude::*, px, rgb, AnyElement, Context, MouseButton, Window};

use crate::app::CropPreview;
use crate::model::*;
use crate::utils::format_time;
use crate::widgets as w;

impl CropPreview {
    pub(crate) fn render_crop(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The shell reserves 52 px for the header, 3 px for progress, 28 px
        // for the footer and 12 px of page padding above and below the body.
        let body_height = (f32::from(window.viewport_size().height) - 107.0).max(320.0);
        let file_name = self
            .video_path
            .as_ref()
            .and_then(|p| std::path::Path::new(p.as_str()).file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("No file loaded")
            .to_string();
        let s = self.scale();
        let crop_x = self.crop.x * s;
        let crop_y = self.crop.y * s;
        let crop_w = self.crop.w * s;
        let crop_h = self.crop.h * s;

        let preview = if let Some(image) = self.frame_image.clone() {
            div().child(img(image).w(px(PREVIEW_W)).h(px(PREVIEW_H)))
        } else {
            let (title, detail) = if let Some(error) = &self.source_error {
                ("Could not open source".to_string(), error.clone())
            } else {
                match self.engine.state() {
                    crate::preview::PreviewState::Loading => (
                        "Loading preview…".to_string(),
                        "Decoding a frame at the current time.".to_string(),
                    ),
                    crate::preview::PreviewState::Error(error) => {
                        ("Preview unavailable".to_string(), error.clone())
                    }
                    _ => (
                        "No frame loaded".to_string(),
                        "Open a match file, then pull a frame at the current time.".to_string(),
                    ),
                }
            };
            div()
                .w(px(PREVIEW_W))
                .h(px(PREVIEW_H))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(rgb(MUTED))
                .child(div().text_lg().text_color(rgb(TEXT)).child(title))
                .child(div().text_sm().child(detail))
        };

        let start_px = self.start / self.duration * PREVIEW_W;
        let end_px = self.end / self.duration * PREVIEW_W;
        let now_px = self.current_time / self.duration * PREVIEW_W;

        let playing = self.engine.is_playing();
        let show_crop = !playing && !self.engine.is_frame_cropped();
        let mut frame = div()
            .relative()
            .w(px(PREVIEW_W))
            .h(px(PREVIEW_H))
            .bg(rgb(0x000000))
            .overflow_hidden()
            .child(preview);

        if show_crop {
            frame = frame
                .child(w::shadow(
                    crop_x, crop_y, crop_w, crop_h, 0.0, 0.0, PREVIEW_W, crop_y,
                ))
                .child(w::shadow(
                    crop_x,
                    crop_y,
                    crop_w,
                    crop_h,
                    0.0,
                    crop_y + crop_h,
                    PREVIEW_W,
                    PREVIEW_H - crop_y - crop_h,
                ))
                .child(w::shadow(
                    crop_x, crop_y, crop_w, crop_h, 0.0, crop_y, crop_x, crop_h,
                ))
                .child(w::shadow(
                    crop_x,
                    crop_y,
                    crop_w,
                    crop_h,
                    crop_x + crop_w,
                    crop_y,
                    PREVIEW_W - crop_x - crop_w,
                    crop_h,
                ))
                .child(
                    div()
                        .id("crop")
                        .absolute()
                        .top(px(crop_y))
                        .left(px(crop_x))
                        .w(px(crop_w))
                        .h(px(crop_h))
                        .border_1()
                        .border_color(rgb(0xffffff))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, event: &gpui::MouseDownEvent, _window, cx| {
                                let (mx, my) =
                                    (f32::from(event.position.x), f32::from(event.position.y));
                                this.begin_drag(DragMode::Move, mx, my, cx);
                                cx.notify();
                            }),
                        ),
                )
                .child(w::handle(cx, "nw", crop_x, crop_y, DragMode::ResizeNW))
                .child(w::handle(
                    cx,
                    "ne",
                    crop_x + crop_w,
                    crop_y,
                    DragMode::ResizeNE,
                ))
                .child(w::handle(
                    cx,
                    "sw",
                    crop_x,
                    crop_y + crop_h,
                    DragMode::ResizeSW,
                ))
                .child(w::handle(
                    cx,
                    "se",
                    crop_x + crop_w,
                    crop_y + crop_h,
                    DragMode::ResizeSE,
                ));
        }

        let stage = div()
            .flex_shrink_0()
            .h(px(412.0))
            .flex()
            .items_center()
            .justify_center()
            .bg(rgb(0x070809))
            .border_1()
            .border_color(rgb(BORDER))
            .rounded_md()
            .p_4()
            .child(frame);

        let timeline = w::panel()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(w::section_label("Timeline"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(format!("{:.2}s selected", self.end - self.start)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .justify_between()
                    .w(px(PREVIEW_W))
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(format_time(0.0))
                    .child(format_time(self.duration * 0.25))
                    .child(format_time(self.duration * 0.5))
                    .child(format_time(self.duration * 0.75))
                    .child(format_time(self.duration)),
            )
            .child(
                div()
                    .id("timeline")
                    .relative()
                    .h(px(44.0))
                    .w(px(PREVIEW_W))
                    .bg(rgb(0x0b0d10))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .rounded_sm()
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &gpui::MouseDownEvent, _window, cx| {
                            this.begin_scrub(f32::from(event.position.x), cx);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(start_px))
                            .top(px(0.0))
                            .w(px((end_px - start_px).max(1.0)))
                            .h(px(44.0))
                            .bg(gpui::rgba(0x3b82f633)),
                    )
                    .child(w::marker(start_px, gpui::green()))
                    .child(w::marker(end_px, gpui::red()))
                    .child(w::trim_handle(
                        cx,
                        "trim-in",
                        start_px,
                        gpui::green(),
                        DragMode::TrimIn,
                    ))
                    .child(w::trim_handle(
                        cx,
                        "trim-out",
                        end_px,
                        gpui::red(),
                        DragMode::TrimOut,
                    ))
                    .child(w::playhead(now_px)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .opacity(if self.can_transport() { 1.0 } else { 0.4 })
                    .child(w::button(cx, "Set In", "set-in", |t, _| {
                        t.start = t.current_time.min(t.end - 0.25);
                        t.sync_range();
                    }))
                    .child(w::button(cx, "Set Out", "set-out", |t, _| {
                        t.end = t.current_time.max(t.start + 0.25);
                        t.sync_range();
                    }))
                    .child(w::button_cx(cx, "Frame", "frame-now", |t, _, cx| {
                        t.refresh_frame(cx);
                    }))
                    .child(w::button_cx(
                        cx,
                        "Play / Pause",
                        "toggle-playback",
                        |t, _, cx| {
                            t.toggle_playback(cx);
                        },
                    ))
                    .child(w::button_cx(cx, "Stop", "stop-playback", |t, _, cx| {
                        t.stop_playback(cx);
                    }))
                    .child(w::button_cx(cx, "Loop", "toggle-loop", |t, _, _| {
                        t.toggle_loop();
                    }))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(if self.looping { ACCENT } else { MUTED }))
                            .child(if self.looping { "loop on" } else { "loop off" }),
                    )
                    .child(w::button_cx(
                        cx,
                        "Quality",
                        "preview-quality",
                        |t, _, cx| {
                            t.toggle_preview_quality(cx);
                        },
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(format!("quality {}", self.preview_quality.label())),
                    )
                    .when(
                        matches!(
                            self.proxy_status,
                            crate::preview::ProxyStatus::Preparing { .. }
                        ),
                        |row| {
                            row.child(w::button_cx(
                                cx,
                                "Cancel build",
                                "cancel-proxy",
                                |t, _, cx| t.cancel_proxy(cx),
                            ))
                        },
                    )
                    .child(w::button(cx, "ffplay", "play-preview", |t, _| {
                        t.play_external_preview();
                    }))
                    .child(w::button_cx(cx, "Mute", "mute", |t, _, _| {
                        t.toggle_mute();
                    }))
                    .child(w::button_cx(cx, "Vol -", "volume-down", |t, _, _| {
                        t.adjust_volume(-0.1);
                    }))
                    .child(w::button_cx(cx, "Vol +", "volume-up", |t, _, _| {
                        t.adjust_volume(0.1);
                    }))
                    .child(div().text_xs().text_color(rgb(MUTED)).child(format!(
                        "vol {:.0}%{}",
                        self.volume * 100.0,
                        if self.audio_muted { " · muted" } else { "" }
                    )))
                    .child(div().ml_auto().text_xs().text_color(rgb(MUTED)).child(
                        if self.dropped_frames > 0 {
                            format!(
                                "playhead {} · {} dropped",
                                format_time(self.current_time),
                                self.dropped_frames
                            )
                        } else {
                            format!("playhead {}", format_time(self.current_time))
                        },
                    )),
            );

        let inspector = div()
            .id("crop-inspector")
            .w(px(300.0))
            .h_full()
            .flex_shrink_0()
            .overflow_y_scroll()
            .scrollbar_width(px(8.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .pr_1()
                    .child(
                        w::panel()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(w::section_label("Source"))
                            .child(w::stat_row("File", file_name))
                            .child(w::stat_row(
                                "Size",
                                format!("{} × {}", self.video_w as u32, self.video_h as u32),
                            ))
                            .child(w::stat_row("Duration", format_time(self.duration)))
                            .child(w::stat_row("Playback", self.engine.state().label()))
                            .child(w::stat_row("Preview", self.proxy_status.label()))
                            .child(w::stat_row("Audio", self.audio_status.label()))
                            .child(div().mt_2().child(w::button_cx(
                                cx,
                                "Open video…",
                                "select-video",
                                |t, _, cx| t.pick_video(cx),
                            ))),
                    )
                    .child(
                        w::panel()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(w::section_label("Range"))
                            .child(w::stat_row("In", format_time(self.start)))
                            .child(w::stat_row("Out", format_time(self.end)))
                            .child(w::stat_row("Now", format_time(self.current_time)))
                            .child(div().mt_2().text_xs().text_color(rgb(MUTED)).child(
                                "Click the timeline to move the playhead, then set In or Out.",
                            )),
                    )
                    .child(
                        w::panel()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(w::section_label("Crop"))
                            .child(w::stat_row("X", format!("{} px", self.crop.x as u32)))
                            .child(w::stat_row("Y", format!("{} px", self.crop.y as u32)))
                            .child(w::stat_row("Width", format!("{} px", self.crop.w as u32)))
                            .child(w::stat_row("Height", format!("{} px", self.crop.h as u32))),
                    )
                    .child(
                        w::panel()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(w::section_label("Export"))
                            .child(w::stat_row("Status", self.export_status.clone()))
                            .child(w::progress_bar(self.export.clone()))
                            .child(
                                div()
                                    .id("export")
                                    .h(px(36.0))
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .bg(rgb(ACCENT))
                                    .text_color(rgb(0xffffff))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgb(0x2f74e0)))
                                    .child("Export clip")
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.pick_export_path(cx);
                                    })),
                            ),
                    ),
            );

        div()
            .flex()
            .gap_3()
            .h(px(body_height))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(stage)
                    .child(timeline),
            )
            .child(inspector)
            .into_any_element()
    }
}
