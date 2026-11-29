use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, RenderImage};

use crate::app::CropPreview;
use crate::bg;
use crate::model::*;
use crate::preview::{FrameRequest, FrameResult, FrameSource, RawFrame};

pub(crate) struct ProbeMeta {
    pub(crate) w: f32,
    pub(crate) h: f32,
    pub(crate) duration: f32,
}

/// Production frame source: one worker thread runs `ffmpeg` for the newest
/// request and hands back raw BGRA pixels. Requests that queue up while a
/// decode is busy are coalesced to the newest playhead position.
pub(crate) struct FfmpegFrameSource {
    tx: Sender<FrameRequest>,
    rx: Receiver<FrameResult>,
}

impl FfmpegFrameSource {
    pub(crate) fn new() -> Self {
        let (tx, job_rx) = mpsc::channel::<FrameRequest>();
        let (result_tx, rx) = mpsc::channel::<FrameResult>();
        std::thread::spawn(move || {
            while let Ok(mut job) = job_rx.recv() {
                while let Ok(newer) = job_rx.try_recv() {
                    job = newer;
                }
                let result = match extract_frame_at(&job.path, job.time) {
                    Ok(frame) => FrameResult {
                        seq: job.seq,
                        time: job.time,
                        frame: Some(frame),
                        error: None,
                    },
                    Err(error) => FrameResult {
                        seq: job.seq,
                        time: job.time,
                        frame: None,
                        error: Some(error),
                    },
                };
                if result_tx.send(result).is_err() {
                    break;
                }
            }
        });
        Self { tx, rx }
    }
}

impl FrameSource for FfmpegFrameSource {
    fn request(&mut self, request: FrameRequest) {
        let _ = self.tx.send(request);
    }

    fn poll(&mut self) -> Option<FrameResult> {
        self.rx.try_recv().ok()
    }
}

/// Convert raw BGRA pixels into the image type gpui uploads to its atlas.
/// The bytes are already in the order gpui expects, so no channel swap occurs.
pub(crate) fn raw_to_render_image(frame: &RawFrame) -> Option<Arc<RenderImage>> {
    let expected = frame.width as usize * frame.height as usize * 4;
    if frame.width == 0 || frame.height == 0 || frame.bgra.len() != expected {
        return None;
    }
    let buffer = image::RgbaImage::from_raw(frame.width, frame.height, frame.bgra.clone())?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

fn probe_meta(path: &str) -> Option<ProbeMeta> {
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
        .output()
        .ok()?;
    let resp: ProbeResponse = serde_json::from_slice(&output.stdout).ok()?;
    let stream = resp.streams.first().cloned().unwrap_or(ProbeStream {
        width: None,
        height: None,
    });
    let (Some(w), Some(h)) = (stream.width, stream.height) else {
        return None;
    };
    let duration = resp
        .format
        .duration
        .as_deref()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    Some(ProbeMeta {
        w: w as f32,
        h: h as f32,
        duration,
    })
}

fn extract_frame_at(video: &str, time: f32) -> Result<RawFrame, String> {
    let output = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-y",
            "-ss",
            &format!("{time:.3}"),
            "-i",
            video,
            "-frames:v",
            "1",
            "-vf",
            "scale=1280:-2:force_original_aspect_ratio=decrease",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "bgra",
            "-an",
            "-sn",
            "-dn",
            "pipe:1",
        ])
        .output()
        .map_err(|error| format!("Could not start ffmpeg: {error}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = stderr.trim();
        return Err(if message.is_empty() {
            format!("ffmpeg exited with {}", output.status)
        } else {
            message.to_string()
        });
    }

    const WIDTH: usize = 1280;
    let row = WIDTH * 4;
    if output.stdout.is_empty() {
        return Err("ffmpeg returned no preview frame".into());
    }
    if output.stdout.len() % row != 0 {
        return Err("ffmpeg returned an unexpected frame size".into());
    }
    let height = output.stdout.len() / row;
    Ok(RawFrame {
        width: WIDTH as u32,
        height: height as u32,
        bgra: output.stdout,
    })
}

impl CropPreview {
    /// Load a video without blocking the UI: metadata is probed off-thread and
    /// the engine asks the frame source for the first frame.
    pub(crate) fn open_video(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let display = path.display().to_string();
        self.video_path = Some(display.clone().into());
        self.video_w = 0.0;
        self.video_h = 0.0;
        self.current_time = 0.0;
        self.replace_frame_image(None, cx);
        self.engine.load(&display);
        self.ensure_frame_poller(cx);
        self.export_status = "Loading…".into();

        let probe_path = display.clone();
        bg::run(
            cx,
            move || probe_meta(&probe_path),
            move |this, meta, _cx| match meta {
                Some(meta) => {
                    this.video_w = meta.w;
                    this.video_h = meta.h;
                    this.duration = if meta.duration > 0.0 {
                        meta.duration
                    } else {
                        10.0
                    };
                    this.start = 0.0;
                    this.end = this.duration;
                    this.current_time = 0.0;
                    this.crop = CropRect {
                        x: 0.0,
                        y: 0.0,
                        w: meta.w,
                        h: meta.h,
                    };
                    this.export_status = "Idle".into();
                }
                None => {
                    this.export_status = format!("Could not probe {display}");
                }
            },
        );
    }

    /// Ask the engine for a preview frame at `time`. Cheap to call from a click
    /// handler: the decode happens on the frame-source worker.
    pub(crate) fn request_frame(&mut self, time: f32, cx: &mut Context<Self>) {
        if self.video_path.is_none() {
            return;
        }
        self.current_time = time;
        self.engine.seek(time);
        self.ensure_frame_poller(cx);
    }

    /// Force a fresh decode at the current playhead (the Pull Frame action).
    pub(crate) fn refresh_frame(&mut self, cx: &mut Context<Self>) {
        if self.video_path.is_none() {
            return;
        }
        self.engine.refresh();
        self.ensure_frame_poller(cx);
    }

    fn ensure_frame_poller(&mut self, cx: &mut Context<Self>) {
        if self.frame_polling {
            return;
        }
        self.frame_polling = true;
        let view = cx.entity();
        cx.spawn(move |_weak, async_cx: &mut gpui::AsyncApp| {
            let app = async_cx.clone();
            async move {
                loop {
                    gpui::Timer::after(Duration::from_millis(30)).await;
                    let mut stop = false;
                    let applied = app
                        .update(|cx| {
                            view.update(cx, |this, cx| {
                                let previous = this.engine.state().clone();
                                let update = this.engine.tick();
                                let mut changed = previous != update.state;
                                if (this.current_time - update.position).abs() > f32::EPSILON {
                                    this.current_time = update.position;
                                    changed = true;
                                }
                                if let Some(raw) = update.frame {
                                    if let Some(image) = raw_to_render_image(&raw) {
                                        this.replace_frame_image(Some(image), cx);
                                        changed = true;
                                    }
                                }
                                if changed {
                                    cx.notify();
                                }
                                if !this.engine.is_pending() {
                                    this.frame_polling = false;
                                    stop = true;
                                }
                            });
                        })
                        .is_ok();
                    if !applied || stop {
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// Replace the displayed frame and release the previous GPU image.
    pub(crate) fn replace_frame_image(
        &mut self,
        image: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) {
        if let Some(old) = self.frame_image.take() {
            cx.drop_image(old, None);
        }
        self.frame_image = image;
    }

    pub(crate) fn scale(&self) -> f32 {
        if self.video_w <= 0.0 || self.video_h <= 0.0 {
            1.0
        } else {
            (PREVIEW_W / self.video_w).min(PREVIEW_H / self.video_h)
        }
    }

    pub(crate) fn play_external_preview(&self) {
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

    pub(crate) fn seek_timeline(&mut self, x: f32) {
        let t = (x / PREVIEW_W * self.duration).clamp(0.0, self.duration);
        self.current_time = t;
    }

    /// Jump the playhead and refresh the preview frame (Crop tab only, so
    /// scrubbing shortcuts do not spin up ffmpeg from other tabs).
    pub(crate) fn seek_to(&mut self, time: f32, cx: &mut Context<Self>) {
        if self.video_path.is_none() {
            return;
        }
        self.current_time = time.clamp(0.0, self.duration);
        if self.active_tool == Tool::Crop {
            self.request_frame(self.current_time, cx);
        }
    }

    pub(crate) fn seek_by(&mut self, delta: f32, cx: &mut Context<Self>) {
        let target = self.current_time + delta;
        self.seek_to(target, cx);
    }

    pub(crate) fn pick_video(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Video", &["mp4", "mov", "mkv"])
            .pick_file()
        {
            self.open_video(path, cx);
        }
    }

    pub(crate) fn begin_drag(&mut self, mode: DragMode, x: f32, y: f32) {
        self.drag_mode = mode;
        self.drag_last = Some((x, y));
    }

    pub(crate) fn apply_drag(&mut self, x: f32, y: f32) {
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

    pub(crate) fn clamp_crop(&mut self) {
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
}
