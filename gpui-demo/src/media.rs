use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::Context;

use crate::app::CropPreview;
use crate::bg;
use crate::model::*;

pub(crate) struct ProbeMeta {
    pub(crate) w: f32,
    pub(crate) h: f32,
    pub(crate) duration: f32,
}

pub(crate) struct FrameResult {
    pub(crate) seq: u64,
    pub(crate) path: Option<PathBuf>,
    pub(crate) time: f32,
}

struct FrameJob {
    seq: u64,
    path: String,
    time: f32,
}

/// Single worker thread that renders preview frames one at a time.
///
/// Requests are coalesced: when several scrubs queue up while ffmpeg is busy,
/// only the newest playhead position is decoded.
pub(crate) struct FrameWorker {
    tx: Sender<FrameJob>,
    pub(crate) latest: Arc<Mutex<Option<FrameResult>>>,
}

impl FrameWorker {
    pub(crate) fn new() -> Self {
        let (tx, rx): (Sender<FrameJob>, Receiver<FrameJob>) = mpsc::channel();
        let latest: Arc<Mutex<Option<FrameResult>>> = Arc::new(Mutex::new(None));
        let shared = latest.clone();
        std::thread::spawn(move || {
            while let Ok(mut job) = rx.recv() {
                loop {
                    match rx.try_recv() {
                        Ok(newer) => job = newer,
                        Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
                    }
                }
                let frame = extract_frame_at(&job.path, job.time);
                if let Ok(mut slot) = shared.lock() {
                    *slot = Some(FrameResult {
                        seq: job.seq,
                        path: frame,
                        time: job.time,
                    });
                }
            }
        });
        Self { tx, latest }
    }

    fn request(&self, seq: u64, path: &str, time: f32) {
        let _ = self.tx.send(FrameJob {
            seq,
            path: path.to_string(),
            time,
        });
    }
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

fn extract_frame_at(video: &str, time: f32) -> Option<PathBuf> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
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
            video,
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
        Some(out)
    } else {
        None
    }
}

impl CropPreview {
    /// Load a video without blocking the UI: metadata is probed off-thread and
    /// the first frame is requested through the frame worker.
    pub(crate) fn open_video(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let display = path.display().to_string();
        self.video_path = Some(display.clone().into());
        self.video_w = 0.0;
        self.video_h = 0.0;
        self.frame_path = None;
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

        self.request_frame(0.0, cx);
    }

    /// Ask for a preview frame at `time`. Cheap to call from a click handler:
    /// the actual decode happens on the frame worker.
    pub(crate) fn request_frame(&mut self, time: f32, cx: &mut Context<Self>) {
        let Some(video) = self.video_path.clone() else {
            return;
        };
        self.frame_seq += 1;
        let seq = self.frame_seq;
        self.frame_worker.request(seq, video.as_str(), time);
        if !self.frame_polling {
            self.frame_polling = true;
            self.spawn_frame_poller(cx);
        }
    }

    fn spawn_frame_poller(&mut self, cx: &mut Context<Self>) {
        let latest = self.frame_worker.latest.clone();
        let view = cx.entity();
        cx.spawn(move |_weak, async_cx: &mut gpui::AsyncApp| {
            let app = async_cx.clone();
            async move {
                let mut applied = 0u64;
                // Back off while idle so a parked preview does not wake the
                // executor 12 times a second forever.
                let mut wait_ms = 60u64;
                loop {
                    gpui::Timer::after(Duration::from_millis(wait_ms)).await;
                    let ready = { latest.lock().ok().and_then(|mut guard| guard.take()) };
                    let Some(frame) = ready else {
                        wait_ms = (wait_ms * 2).min(250);
                        continue;
                    };
                    wait_ms = 60;
                    if frame.seq <= applied {
                        continue;
                    }
                    applied = frame.seq;
                    let ok = app
                        .update(|cx| {
                            view.update(cx, |this, cx| {
                                // A newer scrub already went out: skip this frame.
                                if frame.seq == this.frame_seq {
                                    if let Some(path) = frame.path {
                                        this.frame_path = Some(path);
                                        this.current_time = frame.time;
                                    }
                                }
                                cx.notify();
                            });
                        })
                        .is_ok();
                    if !ok {
                        break;
                    }
                }
            }
        })
        .detach();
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
