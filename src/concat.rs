use std::path::PathBuf;
use std::process::{Command, Stdio};

use gpui::{div, prelude::*, px, rgb, AnyElement, ClickEvent, Context};

use crate::app::CropPreview;
use crate::bg;
use crate::export;
use crate::model::*;
use crate::utils::{format_time, probe_duration};
use crate::widgets;

/// Run the stream-copy concat on the calling (worker) thread, publishing
/// progress snapshots as ffmpeg works through the sequence.
fn concat_clips(
    list_path: &std::path::Path,
    out: &std::path::Path,
    total: f32,
    report: &mut dyn FnMut(ExportState),
) {
    let mut state = ExportState {
        duration: total,
        status: "Concatenating…".into(),
        ..Default::default()
    };
    report(state.clone());

    let mut child = match Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
            list_path.to_str().unwrap_or("list.txt"),
            "-c",
            "copy",
            "-y",
            "-progress",
            "pipe:2",
            "-nostats",
            out.to_str().unwrap_or("concat.mp4"),
        ])
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            let _ = std::fs::remove_file(list_path);
            state.error = Some(format!("ffmpeg not found: {e}"));
            state.status = "Error".into();
            state.done = true;
            report(state);
            return;
        }
    };

    export::stream_progress(&mut child, &mut state, report);
    let _ = std::fs::remove_file(list_path);

    match child.wait() {
        Ok(s) if s.success() => {
            state.progress = 1.0;
            state.status = "Done".into();
            state.done = true;
        }
        Ok(s) => {
            let tail = state
                .logs
                .iter()
                .rev()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join(" | ");
            state.status = "Error".into();
            state.error = Some(format!("ffmpeg exited {:?}: {tail}", s.code()));
            state.done = true;
        }
        Err(e) => {
            state.status = "Error".into();
            state.error = Some(e.to_string());
            state.done = true;
        }
    }
    report(state);
}

impl CropPreview {
    pub(crate) fn add_concat_files(&mut self, cx: &mut Context<Self>) {
        let view = cx.entity();
        cx.spawn(move |_weak, async_cx: &mut gpui::AsyncApp| {
            let app = async_cx.clone();
            async move {
                gpui::Timer::after(std::time::Duration::from_millis(1)).await;
                let Some(handles) = rfd::AsyncFileDialog::new()
                    .add_filter("Video", &["mp4", "mov", "mkv"])
                    .pick_files()
                    .await
                else {
                    return;
                };
                let paths = handles
                    .iter()
                    .map(|handle| handle.path().to_path_buf())
                    .collect::<Vec<_>>();
                let _ = app.update(|cx| {
                    view.update(cx, |this, cx| {
                        this.add_concat_paths(paths, cx);
                        cx.notify();
                    });
                });
            }
        })
        .detach();
    }

    fn add_concat_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        self.invalidate_concat_output();
        for path in &paths {
            self.concat_files.push(path.clone());
            self.concat_durations.push(0.0);
        }
        self.concat_status = format!("{} clip(s) · probing…", self.concat_files.len());

        // ffprobe takes ~100ms per clip: run it off the UI thread and fold the
        // results back in on the foreground executor.
        let probes = paths.clone();
        bg::run(
            cx,
            move || {
                probes
                    .iter()
                    .map(|p| (p.clone(), probe_duration(p.to_str().unwrap_or(""))))
                    .collect::<Vec<(PathBuf, f32)>>()
            },
            |this, durations, _cx| {
                for (path, dur) in durations {
                    if let Some(i) = this.concat_files.iter().position(|p| *p == path) {
                        if let Some(slot) = this.concat_durations.get_mut(i) {
                            *slot = dur;
                        }
                    }
                }
                this.concat_status = format!("{} clip(s)", this.concat_files.len());
            },
        );
    }

    pub(crate) fn move_concat(&mut self, dir: isize) {
        if self.concat_files.is_empty() {
            return;
        }
        let i = self.concat_selected.min(self.concat_files.len() - 1);
        let j = (i as isize + dir).clamp(0, self.concat_files.len() as isize - 1) as usize;
        if i != j {
            self.concat_files.swap(i, j);
            self.concat_durations.swap(i, j);
            self.concat_selected = j;
            self.invalidate_concat_output();
        }
    }

    pub(crate) fn remove_concat(&mut self) {
        if self.concat_files.is_empty() {
            return;
        }
        let i = self.concat_selected.min(self.concat_files.len() - 1);
        self.concat_files.remove(i);
        self.concat_durations.remove(i);
        self.concat_selected = i.saturating_sub(1);
        self.concat_status = format!("{} clip(s)", self.concat_files.len());
        self.invalidate_concat_output();
    }

    /// A finished export belongs to the sequence that produced it. Any edit to
    /// that sequence stales the file, so the upload screen must not offer it.
    fn invalidate_concat_output(&mut self) {
        self.concat_output = None;
    }

    pub(crate) fn pick_concat_export_path(&mut self, cx: &mut Context<Self>) {
        if self.concat_exporting {
            return;
        }
        if self.concat_files.len() < 2 {
            self.concat_status = "Add at least 2 clips".into();
            return;
        }
        let view = cx.entity();
        cx.spawn(move |_weak, async_cx: &mut gpui::AsyncApp| {
            let app = async_cx.clone();
            async move {
                gpui::Timer::after(std::time::Duration::from_millis(1)).await;
                let Some(handle) = rfd::AsyncFileDialog::new()
                    .add_filter("MP4", &["mp4"])
                    .save_file()
                    .await
                else {
                    return;
                };
                let path = handle.path().to_path_buf();
                let _ = app.update(|cx| {
                    view.update(cx, |this, cx| {
                        this.start_concat_export(path, cx);
                        cx.notify();
                    });
                });
            }
        })
        .detach();
    }

    fn start_concat_export(&mut self, out: PathBuf, cx: &mut Context<Self>) {
        if self.concat_exporting {
            return;
        }
        let manifest = self
            .concat_files
            .iter()
            .map(|p| format!("file '{}'", p.display().to_string().replace('\'', "'\\''")))
            .collect::<Vec<_>>()
            .join("\n");
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let list_path = std::env::temp_dir().join(format!("gpui-concat-list-{stamp}.txt"));
        if std::fs::write(&list_path, manifest).is_err() {
            self.concat_status = "Failed to write list".into();
            return;
        }

        self.concat_exporting = true;
        self.concat_output = None;
        self.concat_status = "Concatenating…".into();

        // Never block the UI thread on ffmpeg: hand the work to a worker thread
        // and apply its progress snapshots from the foreground executor so the
        // window keeps repainting.
        let total: f32 = self.concat_durations.iter().sum();
        {
            let mut state = self.concat_export.lock().unwrap();
            *state = ExportState {
                duration: total,
                status: "Concatenating…".into(),
                ..Default::default()
            };
        }

        let out_arg = out.clone();
        let saved_path = out.clone();
        let out_label = out.display().to_string();
        bg::run_streaming(
            cx,
            move |report| concat_clips(&list_path, &out_arg, total, report),
            move |this, state: ExportState, _cx| {
                this.concat_exporting = !state.done;
                this.concat_status = match &state.error {
                    Some(err) => format!("Concat failed: {err}"),
                    None if state.done => format!("Saved {out_label}"),
                    None if state.duration > 0.0 => {
                        format!("Concatenating… {:.0}%", state.progress * 100.0)
                    }
                    None => format!("Concatenating… {:.1}s", state.current_time),
                };
                if state.done && state.error.is_none() {
                    this.concat_output = Some(saved_path.clone());
                }
                if let Ok(mut shared) = this.concat_export.lock() {
                    *shared = state;
                }
            },
        );
    }

    pub(crate) fn render_concat(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let concat_total: f32 = self.concat_durations.iter().sum::<f32>().max(1.0);
        let exporting = self.concat_exporting;
        let mut concat_clips = Vec::new();
        for (i, path) in self.concat_files.iter().enumerate() {
            let dur = self.concat_durations.get(i).copied().unwrap_or(1.0);
            let width = (700.0 * dur / concat_total).max(36.0);
            let selected = i == self.concat_selected;
            let label = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("clip")
                .to_string();
            concat_clips.push(
                div()
                    .id(("concat-clip", i))
                    .w(px(width))
                    .h(px(72.0))
                    .bg(if selected {
                        rgb(0x1f3a60)
                    } else {
                        rgb(PANEL_ALT)
                    })
                    .border_1()
                    .border_color(if selected { rgb(ACCENT) } else { rgb(BORDER) })
                    .rounded_sm()
                    .px_2()
                    .py_1()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .justify_between()
                    .text_sm()
                    .text_color(rgb(TEXT))
                    .cursor_pointer()
                    .child(label)
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(format_time(dur)),
                    )
                    .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                        this.concat_selected = i;
                        cx.notify();
                    })),
            );
        }

        let track = if self.concat_files.is_empty() {
            div()
                .h(px(140.0))
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .border_1()
                .border_color(rgb(BORDER))
                .border_dashed()
                .rounded_md()
                .text_color(rgb(MUTED))
                .child("Add clips to build a sequence")
        } else {
            div()
                .h(px(140.0))
                .w_full()
                .p_3()
                .flex()
                .items_center()
                .gap_1()
                .bg(rgb(0x0b0d10))
                .border_1()
                .border_color(rgb(BORDER))
                .rounded_md()
                .children(concat_clips)
        };

        div()
            .flex()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(widgets::section_label("Sequence · V1"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child(format!(
                                        "{} clip(s) · {}",
                                        self.concat_files.len(),
                                        format_time(concat_total)
                                    )),
                            ),
                    )
                    .child(track)
                    .child(
                        widgets::panel()
                            .flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .id("concat-add")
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
                                    .child("Add clips")
                                    .on_click(cx.listener(
                                        |this, _event: &ClickEvent, _window, cx| {
                                            this.add_concat_files(cx);
                                            cx.notify();
                                        },
                                    )),
                            )
                            .child(widgets::button(cx, "← Move", "concat-left", |t, _| {
                                t.move_concat(-1);
                            }))
                            .child(widgets::button(cx, "Move →", "concat-right", |t, _| {
                                t.move_concat(1);
                            }))
                            .child(widgets::button(cx, "Remove", "concat-remove", |t, _| {
                                t.remove_concat();
                            }))
                            .child(
                                div()
                                    .ml_auto()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child(self.concat_status.clone()),
                            ),
                    ),
            )
            .child(
                div()
                    .w(px(300.0))
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        widgets::panel()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(widgets::section_label("Sequence"))
                            .child(widgets::stat_row(
                                "Clips",
                                self.concat_files.len().to_string(),
                            ))
                            .child(widgets::stat_row("Total", format_time(concat_total)))
                            .child(widgets::stat_row(
                                "Selected",
                                format!("Clip {}", self.concat_selected + 1),
                            ))
                            .child(
                                div()
                                    .mt_2()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child("Order here is the order FFmpeg concatenates. Use Move to reorder."),
                            ),
                    )
                    .child({
                        let mut export_panel = widgets::panel()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(widgets::section_label("Export"))
                            .child(
                                div()
                                    .id("concat-export")
                                    .h(px(36.0))
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .bg(rgb(if exporting { PANEL_ALT } else { ACCENT }))
                                    .text_color(rgb(if exporting { MUTED } else { 0xffffff }))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgb(0x2f74e0)))
                                    .child(if exporting {
                                        "Concatenating…"
                                    } else {
                                        "Export sequence"
                                    })
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.pick_concat_export_path(cx);
                                        cx.notify();
                                    })),
                            );
                        if exporting {
                            export_panel = export_panel
                                .child(widgets::progress_bar(self.concat_export.clone()));
                        }
                        let has_output = self.concat_output.is_some();
                        if has_output {
                            export_panel = export_panel
                                .child(
                                    div()
                                        .id("concat-upload")
                                        .h(px(36.0))
                                        .w_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .bg(rgb(PANEL_ALT))
                                        .border_1()
                                        .border_color(rgb(BORDER))
                                        .rounded_sm()
                                        .text_color(rgb(TEXT))
                                        .cursor_pointer()
                                        .hover(|s| {
                                            s.bg(rgb(0x262b32))
                                                .border_color(rgb(ACCENT))
                                                .text_color(rgb(0xffffff))
                                        })
                                        .child("Upload to YouTube")
                                        .on_click(cx.listener(
                                            |this, _event: &ClickEvent, _window, cx| {
                                                this.open_upload(cx);
                                                cx.notify();
                                            },
                                        )),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(MUTED))
                                        .child("Opens the upload screen (⌘U)."),
                                );
                        } else {
                            export_panel = export_panel.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child("Export the sequence to enable upload."),
                            );
                        }
                        export_panel.child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child("Concat uses stream copy. Keep clips from the same camera and recording mode for clean results."),
                        )
                    }),
            )
            .into_any_element()
    }
}
