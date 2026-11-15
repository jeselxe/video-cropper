use std::process::Command;

use crate::app::CropPreview;
use crate::model::*;

impl CropPreview {
    pub(crate) fn scale(&self) -> f32 {
        if self.video_w <= 0.0 || self.video_h <= 0.0 {
            1.0
        } else {
            (PREVIEW_W / self.video_w).min(PREVIEW_H / self.video_h)
        }
    }

    pub(crate) fn probe(&mut self, path: &str) {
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

    pub(crate) fn extract_frame(&mut self, time: f32) {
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
