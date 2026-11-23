use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{div, prelude::*, px, rgb, AnyElement, ClickEvent, Context};
use rfd::FileDialog;

use crate::app::CropPreview;
use crate::model::*;
use crate::utils::{format_time, probe_duration};
use crate::widgets;

impl CropPreview {
    pub(crate) fn add_concat_files(&mut self, cx: &mut Context<Self>) {
        let Some(paths) = FileDialog::new()
            .add_filter("Video", &["mp4", "mov", "mkv"])
            .pick_files()
        else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        for path in &paths {
            self.concat_files.push(path.clone());
            self.concat_durations.push(0.0);
        }
        self.concat_status = format!("{} clip(s) · probing…", self.concat_files.len());

        // ffprobe takes ~100ms per clip: run it off the UI thread and fold the
        // results back in on the foreground executor.
        let probed: Arc<Mutex<Option<Vec<(PathBuf, f32)>>>> = Arc::new(Mutex::new(None));
        let worker = probed.clone();
        std::thread::spawn(move || {
            let durations = paths
                .iter()
                .map(|p| (p.clone(), probe_duration(p.to_str().unwrap_or(""))))
                .collect::<Vec<_>>();
            *worker.lock().unwrap() = Some(durations);
        });

        let view = cx.entity();
        cx.spawn(|_weak, async_cx: &mut gpui::AsyncApp| {
            let app = async_cx.clone();
            async move {
                loop {
                    gpui::Timer::after(Duration::from_millis(120)).await;
                    let ready = { probed.lock().unwrap().clone() };
                    let Some(durations) = ready else {
                        continue;
                    };
                    let _ = app.update(|cx| {
                        let _ = view.update(cx, |this, cx| {
                            for (path, dur) in durations {
                                if let Some(i) = this.concat_files.iter().position(|p| *p == path) {
                                    if let Some(slot) = this.concat_durations.get_mut(i) {
                                        *slot = dur;
                                    }
                                }
                            }
                            this.concat_status = format!("{} clip(s)", this.concat_files.len());
                            cx.notify();
                        });
                    });
                    break;
                }
            }
        })
        .detach();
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
    }

    pub(crate) fn export_concat(&mut self, cx: &mut Context<Self>) {
        if self.concat_exporting {
            return;
        }
        if self.concat_files.len() < 2 {
            self.concat_status = "Add at least 2 clips".into();
            return;
        }
        let Some(out) = FileDialog::new().add_filter("MP4", &["mp4"]).save_file() else {
            return;
        };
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
        self.concat_status = "Concatenating…".into();

        // Never block the UI thread on ffmpeg: hand the work to a worker thread
        // and poll its result from the foreground executor so the window keeps
        // repainting.
        let result: Arc<Mutex<Option<Result<(), String>>>> = Arc::new(Mutex::new(None));
        let worker = result.clone();
        let list_arg = list_path.clone();
        let out_arg = out.clone();
        std::thread::spawn(move || {
            let output = Command::new("ffmpeg")
                .args([
                    "-hide_banner",
                    "-f",
                    "concat",
                    "-safe",
                    "0",
                    "-i",
                    list_arg.to_str().unwrap_or("list.txt"),
                    "-c",
                    "copy",
                    "-y",
                    out_arg.to_str().unwrap_or("concat.mp4"),
                ])
                .output();
            let _ = std::fs::remove_file(&list_arg);
            let res = match output {
                Ok(o) if o.status.success() => Ok(()),
                Ok(o) => {
                    let stderr = String::from_utf8_lossy(&o.stderr);
                    let lines: Vec<&str> = stderr.lines().rev().take(3).collect();
                    let tail = lines.into_iter().rev().collect::<Vec<_>>().join(" | ");
                    Err(format!("ffmpeg exited {:?}: {tail}", o.status.code()))
                }
                Err(e) => Err(format!("ffmpeg not found: {e}")),
            };
            *worker.lock().unwrap() = Some(res);
        });

        let out_label = out.display().to_string();
        let view = cx.entity();
        cx.spawn(|_weak, async_cx: &mut gpui::AsyncApp| {
            let app = async_cx.clone();
            async move {
                loop {
                    gpui::Timer::after(Duration::from_millis(200)).await;
                    let finished = { result.lock().unwrap().clone() };
                    let Some(res) = finished else {
                        continue;
                    };
                    let _ = app.update(|cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.concat_exporting = false;
                            this.concat_status = match res {
                                Ok(()) => format!("Saved {out_label}"),
                                Err(e) => format!("Concat failed: {e}"),
                            };
                            cx.notify();
                        });
                    });
                    break;
                }
            }
        })
        .detach();
    }

    pub(crate) fn render_concat(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let concat_total: f32 = self.concat_durations.iter().sum::<f32>().max(1.0);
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
                    .child(
                        widgets::panel()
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
                                    .bg(rgb(if self.concat_exporting {
                                        PANEL_ALT
                                    } else {
                                        ACCENT
                                    }))
                                    .text_color(rgb(if self.concat_exporting {
                                        MUTED
                                    } else {
                                        0xffffff
                                    }))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgb(0x2f74e0)))
                                    .child(if self.concat_exporting {
                                        "Concatenating…"
                                    } else {
                                        "Export sequence"
                                    })
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.export_concat(cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child("Concat uses stream copy. Keep clips from the same camera and recording mode for clean results."),
                            ),
                    ),
            )
            .into_any_element()
    }
}
