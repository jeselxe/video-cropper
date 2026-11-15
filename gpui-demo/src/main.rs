use chrono::Datelike;
use gpui::{
    div, img, prelude::*, px, rgb, size, uniform_list, AnyElement, App, Bounds, ClickEvent,
    Context, MouseButton, MouseMoveEvent, SharedString, Window, WindowBounds, WindowOptions,
};
use rfd::FileDialog;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    Crop,
    Concat,
    Cover,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragMode {
    None,
    Move,
    ResizeNW,
    ResizeNE,
    ResizeSW,
    ResizeSE,
    TrimIn,
    TrimOut,
}

#[derive(Clone, Copy)]
struct CropRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

#[derive(Clone, Default)]
struct ExportState {
    progress: f32,
    current_time: f32,
    duration: f32,
    status: String,
    logs: Vec<String>,
    done: bool,
    error: Option<String>,
}

#[derive(serde::Deserialize, Clone)]
struct ProbeStream {
    width: Option<u32>,
    height: Option<u32>,
}
#[derive(serde::Deserialize)]
struct ProbeFormat {
    duration: Option<String>,
}
#[derive(serde::Deserialize)]
struct ProbeResponse {
    streams: Vec<ProbeStream>,
    format: ProbeFormat,
}

#[derive(serde::Deserialize, Clone)]
struct CoverTeam {
    key: String,
    name: String,
    logo: String,
    city: Option<String>,
}

struct CropPreview {
    active_tool: Tool,
    video_path: Option<SharedString>,
    video_w: f32,
    video_h: f32,
    crop: CropRect,
    start: f32,
    end: f32,
    duration: f32,
    current_time: f32,
    frame_path: Option<PathBuf>,
    processing: bool,
    export_status: String,
    export: Arc<Mutex<ExportState>>,
    drag_mode: DragMode,
    drag_last: Option<(f32, f32)>,
    concat_files: Vec<PathBuf>,
    concat_durations: Vec<f32>,
    concat_selected: usize,
    concat_status: String,
    cover_teams: Vec<CoverTeam>,
    cover_backgrounds: Vec<String>,
    cover_home: usize,
    cover_away: usize,
    cover_home_score: u32,
    cover_away_score: u32,
    cover_competition: char,
    cover_matchday: u32,
    cover_date: String,
    cover_bg: usize,
    cover_strict: bool,
    cover_status: String,
    cover_path: Option<PathBuf>,
    cover_team_menu: Option<bool>,
    cover_date_picker: bool,
    cover_calendar_month: chrono::NaiveDate,
    cover_edit_field: Option<u8>,
}

const PREVIEW_W: f32 = 640.0;
const PREVIEW_H: f32 = 360.0;
const BG: u32 = 0x0e1013;
const PANEL: u32 = 0x171a1f;
const PANEL_ALT: u32 = 0x20242a;
const BORDER: u32 = 0x2c3138;
const TEXT: u32 = 0xe6e8eb;
const MUTED: u32 = 0x8b929b;
const ACCENT: u32 = 0x3b82f6;

impl CropPreview {
    fn scale(&self) -> f32 {
        if self.video_w <= 0.0 || self.video_h <= 0.0 {
            1.0
        } else {
            (PREVIEW_W / self.video_w).min(PREVIEW_H / self.video_h)
        }
    }

    fn probe(&mut self, path: &str) {
        let output = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=width,height:format=duration",
                "-of",
                "json",
                path,
            ])
            .output();
        let Ok(output) = output else {
            return;
        };
        let Ok(resp): Result<ProbeResponse, _> = serde_json::from_slice(&output.stdout) else {
            return;
        };
        let stream = resp.streams.first().cloned().unwrap_or(ProbeStream {
            width: None,
            height: None,
        });
        let (Some(w), Some(h)) = (stream.width, stream.height) else {
            return;
        };
        let dur: f32 = resp
            .format
            .duration
            .as_deref()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0.0);
        self.video_w = w as f32;
        self.video_h = h as f32;
        self.duration = if dur > 0.0 { dur } else { 10.0 };
        self.start = 0.0;
        self.end = self.duration;
        self.current_time = 0.0;
        self.crop = CropRect {
            x: 0.0,
            y: 0.0,
            w: self.video_w,
            h: self.video_h,
        };
    }

    fn clamp_crop(&mut self) {
        let min_size = 16.0;
        if self.crop.w < min_size {
            self.crop.w = min_size;
        }
        if self.crop.h < min_size {
            self.crop.h = min_size;
        }
        self.crop.x = self.crop.x.max(0.0);
        self.crop.y = self.crop.y.max(0.0);
        if self.crop.x + self.crop.w > self.video_w {
            self.crop.w = (self.video_w - self.crop.x).max(min_size);
        }
        if self.crop.y + self.crop.h > self.video_h {
            self.crop.h = (self.video_h - self.crop.y).max(min_size);
        }
    }

    fn extract_frame(&mut self, time: f32) {
        let Some(video) = &self.video_path else {
            return;
        };
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let out = std::env::temp_dir().join(format!("gpui-cropper-preview-{stamp}.png"));
        let status = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-ss",
                &format!("{time:.3}"),
                "-i",
                video.as_str(),
                "-frames:v",
                "1",
                "-vf",
                "scale=1280:-2:force_original_aspect_ratio=decrease",
                "-update",
                "1",
                "-q:v",
                "3",
                "-an",
                "-sn",
                "-dn",
                out.to_str().unwrap_or("preview.png"),
            ])
            .status();
        if status.map(|s| s.success()).unwrap_or(false) {
            self.frame_path = Some(out);
            self.current_time = time;
        }
    }

    fn play_external_preview(&self) {
        let Some(video) = &self.video_path else {
            return;
        };
        // Decode a preview-sized surrogate instead of the full 5K source.
        // Cropping 5312x2988 HEVC in real time is what causes A/V drift.
        let vf = format!(
            "crop={}:{}:{}:{},scale=1280:-2:flags=fast_bilinear",
            self.crop.w as u32, self.crop.h as u32, self.crop.x as u32, self.crop.y as u32
        );
        let _ = Command::new("ffplay")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-autoexit",
                "-framedrop",
                "-sync",
                "video",
                "-ss",
                &format!("{:.3}", self.start),
                "-t",
                &format!("{:.3}", self.end - self.start),
                "-vf",
                &vf,
                "-window_title",
                "Crop Preview",
                video.as_str(),
            ])
            .spawn();
    }

    fn seek_timeline(&mut self, x: f32) {
        let t = (x / PREVIEW_W * self.duration).clamp(0.0, self.duration);
        self.current_time = t;
    }

    fn begin_drag(&mut self, mode: DragMode, x: f32, y: f32) {
        self.drag_mode = mode;
        self.drag_last = Some((x, y));
    }

    fn apply_drag(&mut self, x: f32, y: f32) {
        let Some((lx, ly)) = self.drag_last else {
            return;
        };
        let dx_px = x - lx;
        if self.drag_mode == DragMode::TrimIn || self.drag_mode == DragMode::TrimOut {
            let dt = dx_px / PREVIEW_W * self.duration;
            match self.drag_mode {
                DragMode::TrimIn => {
                    self.start = (self.start + dt).clamp(0.0, self.end - 0.05);
                }
                DragMode::TrimOut => {
                    self.end = (self.end + dt).clamp(self.start + 0.05, self.duration);
                }
                _ => {}
            }
            self.drag_last = Some((x, y));
            return;
        }
        let s = self.scale();
        let dx = dx_px / s;
        let dy = (y - ly) / s;
        match self.drag_mode {
            DragMode::Move => {
                self.crop.x += dx;
                self.crop.y += dy;
            }
            DragMode::ResizeSE => {
                self.crop.w += dx;
                self.crop.h += dy;
            }
            DragMode::ResizeSW => {
                self.crop.x += dx;
                self.crop.w -= dx;
                self.crop.h += dy;
            }
            DragMode::ResizeNE => {
                self.crop.y += dy;
                self.crop.w += dx;
                self.crop.h -= dy;
            }
            DragMode::ResizeNW => {
                self.crop.x += dx;
                self.crop.y += dy;
                self.crop.w -= dx;
                self.crop.h -= dy;
            }
            DragMode::TrimIn | DragMode::TrimOut | DragMode::None => {}
        }
        self.clamp_crop();
        self.drag_last = Some((x, y));
    }

    fn add_concat_files(&mut self) {
        if let Some(paths) = FileDialog::new()
            .add_filter("Video", &["mp4", "mov", "mkv"])
            .pick_files()
        {
            for path in paths {
                let dur = probe_duration(path.to_str().unwrap_or(""));
                self.concat_files.push(path);
                self.concat_durations.push(dur);
            }
            self.concat_status = format!("{} clip(s)", self.concat_files.len());
        }
    }

    fn move_concat(&mut self, dir: isize) {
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

    fn remove_concat(&mut self) {
        if self.concat_files.is_empty() {
            return;
        }
        let i = self.concat_selected.min(self.concat_files.len() - 1);
        self.concat_files.remove(i);
        self.concat_durations.remove(i);
        self.concat_selected = i.saturating_sub(1);
        self.concat_status = format!("{} clip(s)", self.concat_files.len());
    }

    fn export_concat(&mut self) {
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
        let list_path = std::env::temp_dir().join("gpui-concat-list.txt");
        if std::fs::write(&list_path, manifest).is_err() {
            self.concat_status = "Failed to write list".into();
            return;
        }
        let status = Command::new("ffmpeg")
            .args([
                "-f",
                "concat",
                "-safe",
                "0",
                "-i",
                list_path.to_str().unwrap_or("list.txt"),
                "-c",
                "copy",
                "-y",
                out.to_str().unwrap_or("concat.mp4"),
            ])
            .status();
        self.concat_status = match status {
            Ok(s) if s.success() => "Concat export done".into(),
            Ok(s) => format!("Concat failed: {:?}", s.code()),
            Err(e) => format!("Concat error: {e}"),
        };
    }

    fn cover_move_bg(&mut self, dir: isize) {
        if self.cover_backgrounds.is_empty() {
            return;
        }
        let n = self.cover_backgrounds.len() as isize;
        self.cover_bg = ((self.cover_bg as isize + dir).rem_euclid(n)) as usize;
    }

    fn cover_generate(&mut self) {
        if self.cover_teams.len() < 2 {
            self.cover_status = "Team registry unavailable".into();
            return;
        }
        let home = self.cover_teams[self.cover_home].key.clone();
        let away = self.cover_teams[self.cover_away].key.clone();
        if home == away {
            self.cover_status = "Home and away must differ".into();
            return;
        }
        let dir = cover_dir();
        let output_dir = dir.join("output");
        let bg = self
            .cover_backgrounds
            .get(self.cover_bg)
            .cloned()
            .unwrap_or_default();
        let mut cmd = Command::new("pipenv");
        cmd.current_dir(&dir).args([
            "run",
            "python",
            "cli.py",
            "-l",
            &home,
            "-v",
            &away,
            "-gl",
            &self.cover_home_score.to_string(),
            "-gv",
            &self.cover_away_score.to_string(),
            "-j",
            &self.cover_matchday.to_string(),
            "-f",
            &self.cover_date,
            "-c",
            &self.cover_competition.to_string(),
            "-o",
            output_dir.to_str().unwrap_or("output"),
        ]);
        if !bg.is_empty() {
            cmd.args(["-bg", &bg]);
        }
        if self.cover_strict {
            cmd.arg("--strict");
        }
        let mut result = cmd.output();
        if let Ok(out) = &result {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !out.status.success() && stderr.contains("No module named 'PIL'") {
                // First run on a fresh machine: prepare the copied renderer's venv.
                let _ = Command::new("pipenv")
                    .current_dir(&dir)
                    .args(["run", "pip", "install", "pillow"])
                    .status();
                result = cmd.output();
            }
        }
        match result {
            Ok(out) if out.status.success() => {
                let stdout = String::from_utf8_lossy(&out.stdout).to_string();
                let path = stdout
                    .lines()
                    .find_map(|line| line.split("Portada generada: ").nth(1))
                    .map(PathBuf::from)
                    .map(|p| if p.is_absolute() { p } else { dir.join(p) });
                self.cover_path = path;
                self.cover_status = "Cover generated".into();
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                self.cover_status = if stderr.trim().is_empty() {
                    "Cover generation failed".into()
                } else {
                    stderr.trim().to_string()
                };
            }
            Err(err) => self.cover_status = format!("Could not run pipenv: {err}"),
        }
    }

    fn start_export(&mut self, cx: &mut Context<Self>, output: PathBuf) {
        if self.video_path.is_none() {
            return;
        }
        let video = self.video_path.clone().unwrap();
        let crop = self.crop;
        let start = self.start;
        let duration = self.end - self.start;
        let export = self.export.clone();
        {
            let mut e = export.lock().unwrap();
            e.progress = 0.0;
            e.current_time = 0.0;
            e.duration = duration;
            e.status = "Starting...".into();
            e.logs.clear();
            e.done = false;
            e.error = None;
        }
        self.processing = true;
        self.export_status = "Processing...".into();

        // Poll the worker's shared state on the GPUI foreground executor so the
        // progress bar and log panel animate while FFmpeg is running.
        let export_ui = self.export.clone();
        let view = cx.entity();
        cx.spawn(|_weak, async_cx: &mut gpui::AsyncApp| {
            let app = async_cx.clone();
            async move {
                loop {
                    let snapshot = { export_ui.lock().unwrap().clone() };
                    let done = snapshot.done;
                    let status = if let Some(err) = &snapshot.error {
                        format!("Error: {err}")
                    } else if done {
                        "Done".to_string()
                    } else {
                        "Processing...".to_string()
                    };
                    let ok = app
                        .update(|cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.processing = !done;
                                this.export_status = status;
                                cx.notify();
                            });
                        })
                        .is_ok();
                    if !ok || done {
                        break;
                    }
                    gpui::Timer::after(std::time::Duration::from_millis(250)).await;
                }
            }
        })
        .detach();

        std::thread::spawn(move || {
            let crop_filter = format!(
                "crop={}:{}:{}:{}",
                crop.w as u32, crop.h as u32, crop.x as u32, crop.y as u32
            );
            let start_time_str = format!("{start:.3}");
            let export_duration = format!("{duration:.3}");
            let mut child = match Command::new("ffmpeg")
                .args([
                    "-ss",
                    &start_time_str,
                    "-i",
                    video.as_str(),
                    "-t",
                    &export_duration,
                    "-filter:v",
                    &crop_filter,
                    "-c:v",
                    "libx264",
                    "-c:a",
                    "copy",
                    "-y",
                    "-loglevel",
                    "info",
                    "-progress",
                    "pipe:2",
                    "-nostats",
                    output.to_str().unwrap_or("output.mp4"),
                ])
                .stderr(Stdio::piped())
                .spawn()
            {
                Ok(c) => c,
                Err(e) => {
                    let mut st = export.lock().unwrap();
                    st.error = Some(e.to_string());
                    st.done = true;
                    return;
                }
            };

            let stderr = child.stderr.take().unwrap();
            let reader = BufReader::new(stderr);
            let mut out_time: Option<String> = None;
            for line in reader.lines().flatten() {
                let line = line.trim().to_string();
                if line.is_empty() {
                    continue;
                }
                if let Some((key, value)) = line.split_once('=') {
                    match key {
                        "out_time" => out_time = Some(value.to_string()),
                        "progress" => {
                            let current = out_time
                                .as_deref()
                                .and_then(parse_time_to_seconds)
                                .unwrap_or(0.0);
                            let prog = if duration > 0.0 {
                                (current / duration as f64).clamp(0.0, 1.0) as f32
                            } else {
                                0.0
                            };
                            let mut st = export.lock().unwrap();
                            st.progress = prog;
                            st.current_time = current as f32;
                            st.logs.push(format!("progress {value}"));
                            if st.logs.len() > 30 {
                                st.logs.remove(0);
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
                let mut st = export.lock().unwrap();
                st.logs.push(line);
                if st.logs.len() > 30 {
                    st.logs.remove(0);
                }
            }

            let exit = child.wait();
            let mut st = export.lock().unwrap();
            match exit {
                Ok(s) if s.success() => {
                    st.progress = 1.0;
                    st.status = "Done".into();
                    st.done = true;
                }
                Ok(s) => {
                    st.error = Some(format!("FFmpeg exited with code {:?}", s.code()));
                    st.done = true;
                }
                Err(e) => {
                    st.error = Some(e.to_string());
                    st.done = true;
                }
            }
        });
    }

    fn render_crop(&mut self, cx: &mut Context<Self>) -> AnyElement {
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

        let preview = if let Some(path) = &self.frame_path {
            div().child(img(path.clone()).w(px(PREVIEW_W)).h(px(PREVIEW_H)))
        } else {
            div()
                .w(px(PREVIEW_W))
                .h(px(PREVIEW_H))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(rgb(MUTED))
                .child(
                    div()
                        .text_lg()
                        .text_color(rgb(TEXT))
                        .child("No frame loaded"),
                )
                .child(
                    div()
                        .text_sm()
                        .child("Open a match file, then pull a frame at the current time."),
                )
        };

        let start_px = self.start / self.duration * PREVIEW_W;
        let end_px = self.end / self.duration * PREVIEW_W;
        let now_px = self.current_time / self.duration * PREVIEW_W;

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
            .child(
                div()
                    .relative()
                    .w(px(PREVIEW_W))
                    .h(px(PREVIEW_H))
                    .bg(rgb(0x000000))
                    .overflow_hidden()
                    .child(preview)
                    .child(shadow(
                        crop_x, crop_y, crop_w, crop_h, 0.0, 0.0, PREVIEW_W, crop_y,
                    ))
                    .child(shadow(
                        crop_x,
                        crop_y,
                        crop_w,
                        crop_h,
                        0.0,
                        crop_y + crop_h,
                        PREVIEW_W,
                        PREVIEW_H - crop_y - crop_h,
                    ))
                    .child(shadow(
                        crop_x, crop_y, crop_w, crop_h, 0.0, crop_y, crop_x, crop_h,
                    ))
                    .child(shadow(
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
                                    this.begin_drag(DragMode::Move, mx, my);
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(handle(cx, "nw", crop_x, crop_y, DragMode::ResizeNW))
                    .child(handle(
                        cx,
                        "ne",
                        crop_x + crop_w,
                        crop_y,
                        DragMode::ResizeNE,
                    ))
                    .child(handle(
                        cx,
                        "sw",
                        crop_x,
                        crop_y + crop_h,
                        DragMode::ResizeSW,
                    ))
                    .child(handle(
                        cx,
                        "se",
                        crop_x + crop_w,
                        crop_y + crop_h,
                        DragMode::ResizeSE,
                    )),
            );

        let timeline = panel()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(section_label("Timeline"))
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
                    .w_full()
                    .bg(rgb(0x0b0d10))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .rounded_sm()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, event: &ClickEvent, _window, cx| {
                        let x = f32::from(event.position().x) - 20.0;
                        this.seek_timeline(x);
                        this.extract_frame(this.current_time);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .absolute()
                            .left(px(start_px))
                            .top(px(0.0))
                            .w(px((end_px - start_px).max(1.0)))
                            .h(px(44.0))
                            .bg(gpui::rgba(0x3b82f633)),
                    )
                    .child(marker(start_px, gpui::green()))
                    .child(marker(end_px, gpui::red()))
                    .child(trim_handle(
                        cx,
                        "trim-in",
                        start_px,
                        gpui::green(),
                        DragMode::TrimIn,
                    ))
                    .child(trim_handle(
                        cx,
                        "trim-out",
                        end_px,
                        gpui::red(),
                        DragMode::TrimOut,
                    ))
                    .child(playhead(now_px)),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(button(cx, "Set In", "set-in", |t, _| {
                        t.start = t.current_time.min(t.end - 0.25)
                    }))
                    .child(button(cx, "Set Out", "set-out", |t, _| {
                        t.end = t.current_time.max(t.start + 0.25)
                    }))
                    .child(button(cx, "Frame", "frame-now", |t, _| {
                        t.extract_frame(t.current_time);
                    }))
                    .child(button(cx, "Play Preview", "play-preview", |t, _| {
                        t.play_external_preview();
                    }))
                    .child(
                        div()
                            .ml_auto()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(format!("playhead {}", format_time(self.current_time))),
                    ),
            );

        let inspector =
            div()
                .w(px(300.0))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    panel()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(section_label("Source"))
                        .child(stat_row("File", file_name))
                        .child(stat_row(
                            "Size",
                            format!("{} × {}", self.video_w as u32, self.video_h as u32),
                        ))
                        .child(stat_row("Duration", format_time(self.duration)))
                        .child(div().mt_2().child(button(
                            cx,
                            "Open video…",
                            "select-video",
                            |t, _| {
                                if let Some(path) = FileDialog::new()
                                    .add_filter("Video", &["mp4", "mov", "mkv"])
                                    .pick_file()
                                {
                                    t.video_path = Some(path.display().to_string().into());
                                    t.probe(path.to_str().unwrap_or(""));
                                    t.extract_frame(0.0);
                                }
                            },
                        ))),
                )
                .child(
                    panel()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(section_label("Range"))
                        .child(stat_row("In", format_time(self.start)))
                        .child(stat_row("Out", format_time(self.end)))
                        .child(stat_row("Now", format_time(self.current_time)))
                        .child(
                            div().mt_2().text_xs().text_color(rgb(MUTED)).child(
                                "Click the timeline to move the playhead, then set In or Out.",
                            ),
                        ),
                )
                .child(
                    panel()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(section_label("Crop"))
                        .child(stat_row("X", format!("{} px", self.crop.x as u32)))
                        .child(stat_row("Y", format!("{} px", self.crop.y as u32)))
                        .child(stat_row("Width", format!("{} px", self.crop.w as u32)))
                        .child(stat_row("Height", format!("{} px", self.crop.h as u32))),
                )
                .child(
                    panel()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(section_label("Export"))
                        .child(stat_row("Status", self.export_status.clone()))
                        .child(progress_bar(self.export.clone()))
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
                                    if let Some(out) =
                                        FileDialog::new().add_filter("MP4", &["mp4"]).save_file()
                                    {
                                        this.start_export(cx, out);
                                    }
                                })),
                        ),
                );

        div()
            .flex()
            .gap_3()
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

    fn render_concat(&mut self, cx: &mut Context<Self>) -> AnyElement {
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
                            .child(section_label("Sequence · V1"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child(format!("{} clip(s) · {}", self.concat_files.len(), format_time(concat_total))),
                            ),
                    )
                    .child(track)
                    .child(
                        panel()
                            .flex()
                            .gap_2()
                            .items_center()
                            .child(button(cx, "Add clips", "concat-add", |t, _| {
                                t.add_concat_files();
                            }))
                            .child(button(cx, "← Move", "concat-left", |t, _| {
                                t.move_concat(-1);
                            }))
                            .child(button(cx, "Move →", "concat-right", |t, _| {
                                t.move_concat(1);
                            }))
                            .child(button(cx, "Remove", "concat-remove", |t, _| {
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
                        panel()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(section_label("Sequence"))
                            .child(stat_row("Clips", self.concat_files.len().to_string()))
                            .child(stat_row("Total", format_time(concat_total)))
                            .child(stat_row(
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
                        panel()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(section_label("Export"))
                            .child(
                                div()
                                    .id("concat-export")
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
                                    .child("Export sequence")
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.export_concat();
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

    fn render_team_picker(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let home_menu = self.cover_team_menu.unwrap_or(true);
        let count = self.cover_teams.len();
        let list = uniform_list(
            "cover-team-list",
            count,
            cx.processor(
                move |this: &mut CropPreview, range: std::ops::Range<usize>, _window, cx| {
                    let mut rows = Vec::new();
                    for i in range {
                        let Some(team) = this.cover_teams.get(i) else {
                            continue;
                        };
                        let selected = if home_menu {
                            i == this.cover_home
                        } else {
                            i == this.cover_away
                        };
                        let city = team.city.clone().unwrap_or_default();
                        let logo_path = cover_dir().join("logos").join(&team.logo);
                        rows.push(
                            div()
                                .id(("team-option", i))
                                .h(px(44.0))
                                .px_2()
                                .flex()
                                .items_center()
                                .gap_2()
                                .bg(if selected { rgb(0x1f3a60) } else { rgb(PANEL) })
                                .hover(|s| s.bg(rgb(PANEL_ALT)))
                                .border_b_1()
                                .border_color(rgb(0x23272d))
                                .cursor_pointer()
                                .child(img(logo_path).w(px(26.0)).h(px(26.0)))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .text_sm()
                                                .text_color(rgb(TEXT))
                                                .child(team.name.clone()),
                                        )
                                        .child(div().text_xs().text_color(rgb(MUTED)).child(city)),
                                )
                                .on_click(cx.listener(
                                    move |this, _event: &ClickEvent, _window, cx| {
                                        if home_menu {
                                            this.cover_home = i;
                                        } else {
                                            this.cover_away = i;
                                        }
                                        this.cover_team_menu = None;
                                        cx.notify();
                                    },
                                )),
                        );
                    }
                    rows
                },
            ),
        )
        .h(px(300.0));

        div()
            .absolute()
            .top(px(150.0))
            .right(px(16.0))
            .w(px(360.0))
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .rounded_md()
            .p_2()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_sm().text_color(rgb(TEXT)).child(if home_menu {
                        "Home team"
                    } else {
                        "Away team"
                    }))
                    .child(button(cx, "Close", "cover-team-close", |t, _| {
                        t.cover_team_menu = None;
                    })),
            )
            .child(list)
            .into_any_element()
    }

    fn render_date_picker(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let month = self.cover_calendar_month;
        let selected = chrono::NaiveDate::parse_from_str(&self.cover_date, "%d/%m/%Y").ok();
        let first = month.with_day(1).unwrap_or(month);
        let offset = first.weekday().num_days_from_monday() as i64;
        let start = first - chrono::Duration::days(offset);
        let mut days = Vec::new();
        for i in 0..42 {
            let date = start + chrono::Duration::days(i);
            let in_month = date.month() == month.month() && date.year() == month.year();
            let is_selected = selected == Some(date);
            days.push(
                div()
                    .id(("calendar-day", i as usize))
                    .w(px(40.0))
                    .h(px(32.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(if is_selected {
                        rgb(ACCENT)
                    } else {
                        rgb(PANEL_ALT)
                    })
                    .text_xs()
                    .text_color(if is_selected {
                        rgb(0xffffff)
                    } else if in_month {
                        rgb(TEXT)
                    } else {
                        rgb(MUTED)
                    })
                    .child(date.day().to_string())
                    .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                        this.cover_date = date.format("%d/%m/%Y").to_string();
                        this.cover_date_picker = false;
                        cx.notify();
                    })),
            );
        }

        let weekdays = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
            .into_iter()
            .map(|d| div().w(px(40.0)).text_xs().text_color(rgb(MUTED)).child(d));

        div()
            .absolute()
            .inset_0()
            .bg(gpui::rgba(0x000000aa))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(340.0))
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .rounded_md()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(button(cx, "◀", "calendar-prev", |t, _| {
                                t.cover_calendar_month = t
                                    .cover_calendar_month
                                    .checked_sub_months(chrono::Months::new(1))
                                    .unwrap_or(t.cover_calendar_month)
                            }))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(TEXT))
                                    .child(month.format("%B %Y").to_string()),
                            )
                            .child(button(cx, "▶", "calendar-next", |t, _| {
                                t.cover_calendar_month = t
                                    .cover_calendar_month
                                    .checked_add_months(chrono::Months::new(1))
                                    .unwrap_or(t.cover_calendar_month)
                            })),
                    )
                    .child(div().flex().gap_1().children(weekdays))
                    .child(div().flex().flex_wrap().gap_1().children(days))
                    .child(div().flex().justify_end().child(button(
                        cx,
                        "Close",
                        "calendar-close",
                        |t, _| {
                            t.cover_date_picker = false;
                        },
                    ))),
            )
            .into_any_element()
    }

    fn render_cover(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let home_name = self
            .cover_teams
            .get(self.cover_home)
            .map(|t| t.name.clone())
            .unwrap_or_else(|| "Home".into());
        let away_name = self
            .cover_teams
            .get(self.cover_away)
            .map(|t| t.name.clone())
            .unwrap_or_else(|| "Away".into());
        let home_city = self
            .cover_teams
            .get(self.cover_home)
            .and_then(|t| t.city.clone())
            .unwrap_or_default();
        let away_city = self
            .cover_teams
            .get(self.cover_away)
            .and_then(|t| t.city.clone())
            .unwrap_or_default();
        let home_logo = self
            .cover_teams
            .get(self.cover_home)
            .map(|t| cover_dir().join("logos").join(&t.logo));
        let away_logo = self
            .cover_teams
            .get(self.cover_away)
            .map(|t| cover_dir().join("logos").join(&t.logo));

        let preview = if let Some(path) = &self.cover_path {
            div().child(img(path.clone()).w(px(640.0)).h(px(360.0)))
        } else {
            div()
                .w(px(640.0))
                .h(px(360.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(rgb(MUTED))
                .child(div().text_lg().text_color(rgb(TEXT)).child("No cover yet"))
                .child(
                    div()
                        .text_sm()
                        .child("Set the match details, then generate the 1280×720 cover."),
                )
        };

        let stage = div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgb(0x070809))
            .border_1()
            .border_color(rgb(BORDER))
            .rounded_md()
            .p_4()
            .child(
                div()
                    .w(px(640.0))
                    .h(px(360.0))
                    .bg(rgb(0x000000))
                    .overflow_hidden()
                    .child(preview),
            );

        let competition = if self.cover_competition == 'f' {
            "Femenina"
        } else {
            "Masculina"
        };
        let bg_name = self
            .cover_backgrounds
            .get(self.cover_bg)
            .cloned()
            .unwrap_or_else(|| "Default".into());

        let inspector = div()
            .w(px(360.0))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                panel()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(section_label("Match"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .id("cover-home-select")
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .px_2()
                                    .py_1()
                                    .bg(rgb(PANEL_ALT))
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .hover(|s| s.border_color(rgb(ACCENT)))
                                    .children(
                                        home_logo
                                            .clone()
                                            .map(|path| img(path).w(px(24.0)).h(px(24.0))),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(rgb(TEXT))
                                            .child(format!("{home_name}  ▾")),
                                    )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.cover_team_menu = Some(true);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(step_button(cx, "−", "cover-home-score-down", |t| {
                                        t.cover_home_score = t.cover_home_score.saturating_sub(1)
                                    }))
                                    .child(
                                        div()
                                            .id("cover-home-score-input")
                                            .w(px(44.0))
                                            .h(px(28.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .bg(rgb(PANEL))
                                            .border_1()
                                            .border_color(if self.cover_edit_field == Some(0) {
                                                rgb(ACCENT)
                                            } else {
                                                rgb(BORDER)
                                            })
                                            .rounded_sm()
                                            .text_sm()
                                            .text_color(rgb(TEXT))
                                            .cursor_text()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _event, _window, cx| {
                                                    this.cover_edit_field = Some(0);
                                                    this.cover_home_score = 0;
                                                    cx.notify();
                                                }),
                                            )
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .text_color(rgb(0xffffff))
                                                    .child(self.cover_home_score.to_string()),
                                            ),
                                    )
                                    .child(step_button(cx, "+", "cover-home-score-up", |t| {
                                        t.cover_home_score += 1
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(if home_city.is_empty() {
                                "Home".into()
                            } else {
                                home_city
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .id("cover-away-select")
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .px_2()
                                    .py_1()
                                    .bg(rgb(PANEL_ALT))
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .hover(|s| s.border_color(rgb(ACCENT)))
                                    .children(
                                        away_logo
                                            .clone()
                                            .map(|path| img(path).w(px(24.0)).h(px(24.0))),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(rgb(TEXT))
                                            .child(format!("{away_name}  ▾")),
                                    )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.cover_team_menu = Some(false);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(step_button(cx, "−", "cover-away-score-down", |t| {
                                        t.cover_away_score = t.cover_away_score.saturating_sub(1)
                                    }))
                                    .child(
                                        div()
                                            .id("cover-away-score-input")
                                            .w(px(44.0))
                                            .h(px(28.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .bg(rgb(PANEL))
                                            .border_1()
                                            .border_color(if self.cover_edit_field == Some(1) {
                                                rgb(ACCENT)
                                            } else {
                                                rgb(BORDER)
                                            })
                                            .rounded_sm()
                                            .text_sm()
                                            .text_color(rgb(TEXT))
                                            .cursor_text()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _event, _window, cx| {
                                                    this.cover_edit_field = Some(1);
                                                    this.cover_away_score = 0;
                                                    cx.notify();
                                                }),
                                            )
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .text_color(rgb(0xffffff))
                                                    .child(self.cover_away_score.to_string()),
                                            ),
                                    )
                                    .child(step_button(cx, "+", "cover-away-score-up", |t| {
                                        t.cover_away_score += 1
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(if away_city.is_empty() {
                                "Away".into()
                            } else {
                                away_city
                            }),
                    ),
            )
            .child(
                panel()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(section_label("Cover details"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(rgb(MUTED)).child("Competition"))
                            .child(button(cx, competition, "cover-competition", |t, _| {
                                t.cover_competition =
                                    if t.cover_competition == 'f' { 'm' } else { 'f' }
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(rgb(MUTED)).child("Matchday"))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(step_button(cx, "−", "cover-day-down", |t| {
                                        t.cover_matchday = t.cover_matchday.saturating_sub(1).max(1)
                                    }))
                                    .child(
                                        div()
                                            .id("cover-matchday-input")
                                            .w(px(44.0))
                                            .h(px(28.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .bg(rgb(PANEL))
                                            .border_1()
                                            .border_color(if self.cover_edit_field == Some(2) {
                                                rgb(ACCENT)
                                            } else {
                                                rgb(BORDER)
                                            })
                                            .rounded_sm()
                                            .text_sm()
                                            .text_color(rgb(TEXT))
                                            .cursor_text()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _event, _window, cx| {
                                                    this.cover_edit_field = Some(2);
                                                    this.cover_matchday = 1;
                                                    cx.notify();
                                                }),
                                            )
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .text_color(rgb(0xffffff))
                                                    .child(self.cover_matchday.to_string()),
                                            ),
                                    )
                                    .child(step_button(cx, "+", "cover-day-up", |t| {
                                        t.cover_matchday += 1
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(rgb(MUTED)).child("Date"))
                            .child(
                                div()
                                    .id("cover-date-select")
                                    .flex()
                                    .items_center()
                                    .px_2()
                                    .py_1()
                                    .bg(rgb(PANEL_ALT))
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .hover(|s| s.border_color(rgb(ACCENT)))
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(rgb(TEXT))
                                            .child(format!("{}  ▾", self.cover_date)),
                                    )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.cover_calendar_month =
                                            chrono::NaiveDate::parse_from_str(
                                                &this.cover_date,
                                                "%d/%m/%Y",
                                            )
                                            .ok()
                                            .and_then(|d| d.with_day(1))
                                            .unwrap_or_else(|| chrono::Local::now().date_naive());
                                        this.cover_date_picker = true;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(rgb(MUTED)).child("Background"))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(button(cx, "←", "cover-bg-prev", |t, _| {
                                        t.cover_move_bg(-1)
                                    }))
                                    .child(div().text_sm().text_color(rgb(TEXT)).child(bg_name))
                                    .child(button(cx, "→", "cover-bg-next", |t, _| {
                                        t.cover_move_bg(1)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(rgb(MUTED)).child("Strict"))
                            .child(button(
                                cx,
                                if self.cover_strict { "Sí" } else { "No" },
                                "cover-strict",
                                |t, _| t.cover_strict = !t.cover_strict,
                            )),
                    ),
            )
            .child(
                panel()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(section_label("Generate"))
                    .child(
                        div()
                            .id("cover-generate")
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
                            .child("Generate cover")
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.cover_generate();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child(self.cover_status.clone()),
                            )
                            .child(button(cx, "Open folder", "cover-open-folder", |_, _| {
                                let _ =
                                    Command::new("open").arg(cover_dir().join("output")).spawn();
                            })),
                    ),
            );

        div()
            .flex()
            .gap_3()
            .child(
                div().flex_1().flex().flex_col().gap_3().child(stage).child(
                    panel()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child("1280×720 JPEG · Pillow renderer · local teams and logos"),
                ),
            )
            .child(inspector)
            .into_any_element()
    }
}

fn parse_time_to_seconds(time: &str) -> Option<f64> {
    let mut parts = time.split(':');
    let hours: f64 = parts.next()?.parse().ok()?;
    let minutes: f64 = parts.next()?.parse().ok()?;
    let seconds: f64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(hours * 3600.0 + minutes * 60.0 + seconds.max(0.0))
}

fn cover_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(|p| p.join("cover-generator"))
        .unwrap_or_else(|| PathBuf::from("cover-generator"))
}

fn load_cover_teams() -> Vec<CoverTeam> {
    let path = cover_dir().join("teams.json");
    let mut teams: Vec<CoverTeam> = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    teams.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    teams
}

fn load_cover_backgrounds() -> Vec<String> {
    let dir = cover_dir().join("background");
    let mut files = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| {
                    let path = entry.path();
                    let ext = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp") {
                        path.file_name()
                            .and_then(|n| n.to_str())
                            .map(|n| n.to_string())
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    files.sort();
    files
}

fn probe_duration(path: &str) -> f32 {
    Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
            path,
        ])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<f32>().ok())
        .unwrap_or(5.0)
}

impl gpui::Render for CropPreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let body = match self.active_tool {
            Tool::Crop => self.render_crop(cx),
            Tool::Concat => self.render_concat(cx),
            Tool::Cover => self.render_cover(cx),
        };
        let overlay: AnyElement = if self.cover_team_menu.is_some() {
            self.render_team_picker(cx)
        } else if self.cover_date_picker {
            self.render_date_picker(cx)
        } else {
            div().into_any_element()
        };

        let file_name = self
            .video_path
            .as_ref()
            .and_then(|p| std::path::Path::new(p.as_str()).file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("No source")
            .to_string();
        let export_progress = { self.export.lock().unwrap().progress };

        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(BG))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                let (mx, my) = (f32::from(event.position.x), f32::from(event.position.y));
                if this.drag_mode != DragMode::None {
                    this.apply_drag(mx, my);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.drag_mode = DragMode::None;
                    this.drag_last = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .h(px(52.0))
                    .px_4()
                    .flex()
                    .items_center()
                    .justify_between()
                    .bg(rgb(PANEL))
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().w(px(18.0)).h(px(18.0)).bg(rgb(ACCENT)).rounded_sm())
                            .child(div().text_sm().text_color(rgb(TEXT)).child("VIDEO CROPPER"))
                            .child(
                                div()
                                    .px_2()
                                    .py_1()
                                    .bg(rgb(PANEL_ALT))
                                    .rounded_sm()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child("LOCAL · FFMPEG"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .h_full()
                            .items_center()
                            .child(tab(cx, "Crop & Trim", Tool::Crop, self.active_tool))
                            .child(tab(cx, "Concat", Tool::Concat, self.active_tool))
                            .child(tab(cx, "Cover", Tool::Cover, self.active_tool)),
                    ),
            )
            .child(div().flex_1().p_3().child(body))
            .child(
                div().h(px(3.0)).w_full().bg(rgb(PANEL_ALT)).child(
                    div()
                        .h(px(3.0))
                        .w(gpui::relative(export_progress))
                        .bg(rgb(ACCENT)),
                ),
            )
            .child(
                div()
                    .h(px(28.0))
                    .px_4()
                    .flex()
                    .items_center()
                    .justify_between()
                    .bg(rgb(PANEL))
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(file_name)
                    .child(if self.processing {
                        format!("Exporting… {:.0}%", export_progress * 100.0)
                    } else {
                        match self.active_tool {
                            Tool::Crop => {
                                "Drag the crop box or its handles · Click the timeline to seek"
                                    .to_string()
                            }
                            Tool::Concat => {
                                "Add clips, order the sequence, then export".to_string()
                            }
                            Tool::Cover => {
                                "Set match details, generate the cover, then open the output folder"
                                    .to_string()
                            }
                        }
                    }),
            )
            .child(overlay)
    }
}

fn tab(cx: &mut Context<CropPreview>, label: &'static str, tool: Tool, active: Tool) -> AnyElement {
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

fn panel() -> gpui::Div {
    div()
        .p_2()
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(BORDER))
        .rounded_md()
}

fn section_label(label: &str) -> impl gpui::IntoElement {
    div()
        .text_xs()
        .text_color(rgb(MUTED))
        .child(label.to_string())
}

fn stat_row(label: &str, value: String) -> impl gpui::IntoElement {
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

fn format_time(seconds: f32) -> String {
    let total = seconds.max(0.0);
    let minutes = (total / 60.0).floor() as u32;
    let secs = total % 60.0;
    format!("{minutes:02}:{secs:05.2}")
}

fn shadow(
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

fn button(
    cx: &mut Context<CropPreview>,
    label: &'static str,
    id: &'static str,
    action: fn(&mut CropPreview, &ClickEvent),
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
            action(this, event);
            cx.notify();
        }))
}

fn step_button(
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

fn handle(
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
                this.begin_drag(mode, mx, my);
                cx.notify();
            }),
        )
}

fn marker(x: f32, color: gpui::Hsla) -> impl gpui::IntoElement {
    div()
        .absolute()
        .left(px(x))
        .top(px(0.0))
        .w(px(2.0))
        .h(px(30.0))
        .bg(color)
}

fn playhead(x: f32) -> impl gpui::IntoElement {
    div()
        .absolute()
        .left(px(x - 1.0))
        .top(px(0.0))
        .w(px(2.0))
        .h(px(44.0))
        .bg(rgb(ACCENT))
}

fn trim_handle(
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
                this.begin_drag(mode, mx, my);
                cx.notify();
            }),
        )
}

fn progress_bar(export: Arc<Mutex<ExportState>>) -> impl gpui::IntoElement {
    let (progress, status) = {
        let e = export.lock().unwrap();
        (e.progress, e.status.clone())
    };
    panel()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .w_full()
                .h(px(8.0))
                .bg(rgb(0x2c3036))
                .rounded_sm()
                .overflow_hidden()
                .child(div().h(px(8.0)).w(px(276.0 * progress)).bg(rgb(ACCENT))),
        )
        .child(div().text_sm().text_color(rgb(MUTED)).child(status))
}

fn main() {
    gpui::Application::new().run(|cx: &mut App| {
        let cover_teams = load_cover_teams();
        let cover_backgrounds = load_cover_backgrounds();
        let today = chrono::Local::now().format("%d/%m/%Y").to_string();
        let bounds = Bounds::centered(None, size(px(900.), px(980.0)), cx);
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                move |_, cx| {
                    cx.new(move |_| CropPreview {
                        active_tool: Tool::Crop,
                        video_path: None,
                        video_w: 0.0,
                        video_h: 0.0,
                        crop: CropRect {
                            x: 0.0,
                            y: 0.0,
                            w: 100.0,
                            h: 100.0,
                        },
                        start: 0.0,
                        end: 10.0,
                        duration: 10.0,
                        current_time: 0.0,
                        frame_path: None,
                        processing: false,
                        export_status: "Idle".into(),
                        export: Arc::new(Mutex::new(ExportState::default())),
                        drag_mode: DragMode::None,
                        drag_last: None,
                        concat_files: Vec::new(),
                        concat_durations: Vec::new(),
                        concat_selected: 0,
                        concat_status: "No clips".into(),
                        cover_teams,
                        cover_backgrounds,
                        cover_home: 0,
                        cover_away: 1,
                        cover_home_score: 0,
                        cover_away_score: 0,
                        cover_competition: 'm',
                        cover_matchday: 1,
                        cover_date: today,
                        cover_bg: 0,
                        cover_strict: false,
                        cover_status: "Ready".into(),
                        cover_path: None,
                        cover_team_menu: None,
                        cover_date_picker: false,
                        cover_calendar_month: chrono::Local::now()
                            .date_naive()
                            .with_day(1)
                            .unwrap_or_else(|| chrono::Local::now().date_naive()),
                        cover_edit_field: None,
                    })
                },
            )
            .unwrap();

        let view = window.update(cx, |_, _, cx| cx.entity()).unwrap();
        cx.observe_keystrokes(move |event, _window, cx| {
            let _ = view.update(cx, |this, cx| {
                let Some(field) = this.cover_edit_field else {
                    return;
                };
                let mut changed = false;
                if event.keystroke.key == "escape" {
                    this.cover_edit_field = None;
                    changed = true;
                } else if event.keystroke.key == "backspace" {
                    match field {
                        0 => this.cover_home_score /= 10,
                        1 => this.cover_away_score /= 10,
                        _ => this.cover_matchday = (this.cover_matchday / 10).max(1),
                    }
                    changed = true;
                } else if let Some(text) = &event.keystroke.key_char {
                    for ch in text.chars() {
                        if let Some(d) = ch.to_digit(10) {
                            match field {
                                0 => {
                                    this.cover_home_score =
                                        this.cover_home_score.saturating_mul(10).saturating_add(d)
                                }
                                1 => {
                                    this.cover_away_score =
                                        this.cover_away_score.saturating_mul(10).saturating_add(d)
                                }
                                _ => {
                                    this.cover_matchday =
                                        this.cover_matchday.saturating_mul(10).saturating_add(d)
                                }
                            }
                            changed = true;
                        }
                    }
                }
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();

        cx.activate(true);
    });
}
