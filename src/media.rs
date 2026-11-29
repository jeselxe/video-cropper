use std::io::{BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{Context, RenderImage};

use crate::app::CropPreview;
use crate::bg;
use crate::child::ChildSession;
use crate::model::*;
use crate::preview::{
    FrameRequest, FrameResult, FrameSource, PreviewQuality, RawFrame, SourceProfile, StreamRequest,
    PREVIEW_FRAME_HEIGHT, PREVIEW_FRAME_WIDTH, STREAM_FPS,
};

const STREAM_QUEUE: usize = 4;
const TIMELINE_INSET: f32 = 20.0;

pub(crate) struct ProbeMeta {
    pub(crate) w: f32,
    pub(crate) h: f32,
    pub(crate) duration: f32,
    pub(crate) codec: String,
    pub(crate) identity: String,
}

/// Production frame source. One worker decodes still frames for seeking and
/// Pull Frame; a separate short-lived thread streams playback frames. Stream
/// frames go through a bounded queue so a slow UI drops frames instead of
/// growing memory.
pub(crate) struct FfmpegFrameSource {
    still_tx: Sender<FrameRequest>,
    result_tx: SyncSender<FrameResult>,
    rx: Receiver<FrameResult>,
    stream: Option<ChildSession>,
}

impl FfmpegFrameSource {
    pub(crate) fn new() -> Self {
        let (still_tx, still_rx) = mpsc::channel::<FrameRequest>();
        let (result_tx, rx) = mpsc::sync_channel::<FrameResult>(STREAM_QUEUE);
        let worker_tx = result_tx.clone();
        std::thread::spawn(move || {
            while let Ok(mut job) = still_rx.recv() {
                while let Ok(newer) = still_rx.try_recv() {
                    job = newer;
                }
                let result = match extract_frame_at(&job.path, job.time, job.quality) {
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
                if worker_tx.send(result).is_err() {
                    break;
                }
            }
        });
        Self {
            still_tx,
            result_tx,
            rx,
            stream: None,
        }
    }
}

impl FrameSource for FfmpegFrameSource {
    fn request_still(&mut self, request: FrameRequest) {
        let _ = self.still_tx.send(request);
    }

    fn start_stream(&mut self, request: StreamRequest) {
        self.stop_stream();
        let session = ChildSession::new();
        let thread_stop = session.stop_flag();
        let thread_child = session.child_slot();
        let result_tx = self.result_tx.clone();
        std::thread::spawn(move || run_stream(request, result_tx, thread_stop, thread_child));
        self.stream = Some(session);
    }

    fn stop_stream(&mut self) {
        if let Some(session) = self.stream.take() {
            session.stop();
        }
    }

    fn poll(&mut self) -> Option<FrameResult> {
        self.rx.try_recv().ok()
    }
}

impl Drop for FfmpegFrameSource {
    fn drop(&mut self) {
        self.stop_stream();
    }
}

fn run_stream(
    request: StreamRequest,
    result_tx: SyncSender<FrameResult>,
    stop: Arc<AtomicBool>,
    child_slot: Arc<Mutex<Option<Child>>>,
) {
    let (frame_width, frame_height) = stream_size(request.quality);
    let frame_bytes = (frame_width * frame_height * 4) as usize;
    let filter = stream_filter(request.crop, request.quality);
    let mut command = Command::new("ffmpeg");
    command
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-ss",
            &format!("{:.3}", request.start),
            "-i",
            &request.path,
            "-t",
            &format!("{:.3}", (request.end - request.start).max(0.0)),
            "-vf",
            &filter,
            "-f",
            "rawvideo",
            "-pix_fmt",
            "bgra",
            "-an",
            "-sn",
            "-dn",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = result_tx.send(FrameResult {
                seq: request.seq,
                time: request.start,
                frame: None,
                error: Some(format!("Could not start playback decoder: {error}")),
            });
            return;
        }
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = result_tx.send(FrameResult {
            seq: request.seq,
            time: request.start,
            frame: None,
            error: Some("Playback decoder returned no output".into()),
        });
        return;
    };
    if let Ok(mut slot) = child_slot.lock() {
        *slot = Some(child);
    }

    let mut reader = BufReader::new(stdout);
    let mut index = 0u64;
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let mut bytes = vec![0u8; frame_bytes];
        match reader.read_exact(&mut bytes) {
            Ok(()) => {
                let time = request.start + index as f32 / request.fps.max(1.0);
                index += 1;
                let frame = RawFrame {
                    width: frame_width,
                    height: frame_height,
                    bgra: bytes,
                };
                let result = FrameResult {
                    seq: request.seq,
                    time,
                    frame: Some(frame),
                    error: None,
                };
                if result_tx.send(result).is_err() {
                    break;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(error) => {
                let _ = result_tx.send(FrameResult {
                    seq: request.seq,
                    time: request.start,
                    frame: None,
                    error: Some(format!("Playback decode failed: {error}")),
                });
                break;
            }
        }
    }

    let stopped = stop.load(Ordering::SeqCst);
    let child = child_slot.lock().ok().and_then(|mut slot| slot.take());
    if let Some(mut child) = child {
        if stopped {
            let _ = child.kill();
        }
        let status = child.wait();
        if !stopped {
            if let Ok(status) = status {
                if !status.success() {
                    let _ = result_tx.send(FrameResult {
                        seq: request.seq,
                        time: request.start,
                        frame: None,
                        error: Some("Playback decoder stopped unexpectedly".into()),
                    });
                }
            }
        }
    }
}

fn stream_size(quality: PreviewQuality) -> (u32, u32) {
    match quality {
        PreviewQuality::Full => (PREVIEW_FRAME_WIDTH, PREVIEW_FRAME_HEIGHT),
        PreviewQuality::Fast => (PREVIEW_FRAME_WIDTH / 2, PREVIEW_FRAME_HEIGHT / 2),
    }
}

pub(crate) fn stream_filter(crop: Option<CropRect>, quality: PreviewQuality) -> String {
    let (width, height) = stream_size(quality);
    let mut filters = vec![format!("fps={STREAM_FPS}")];
    if let Some(crop) = crop {
        let x = (crop.x.max(0.0) as u32) & !1;
        let y = (crop.y.max(0.0) as u32) & !1;
        let w = ((crop.w.max(2.0) as u32) & !1).max(2);
        let h = ((crop.h.max(2.0) as u32) & !1).max(2);
        filters.push(format!("crop={w}:{h}:{x}:{y}"));
    }
    filters.push(format!(
        "scale={width}:{height}:force_original_aspect_ratio=decrease"
    ));
    filters.push(format!(
        "pad={width}:{height}:(ow-iw)/2:(oh-ih)/2:color=black"
    ));
    filters.join(",")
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
            "stream=width,height,codec_name:format=duration",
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
        codec_name: None,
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
        codec: stream.codec_name.unwrap_or_else(|| "unknown".into()),
        identity: source_identity(path),
    })
}

fn source_identity(path: &str) -> String {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
    let metadata = std::fs::metadata(path).ok();
    let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
    let modified = metadata
        .and_then(|m| m.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|age| age.as_nanos())
        .unwrap_or(0);
    format!("{}|{}|{}", canonical.display(), size, modified)
}

fn extract_frame_at(video: &str, time: f32, quality: PreviewQuality) -> Result<RawFrame, String> {
    let width: usize = match quality {
        PreviewQuality::Full => 1280,
        PreviewQuality::Fast => 640,
    };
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
            &format!("scale={width}:-2:force_original_aspect_ratio=decrease"),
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

    let row = width * 4;
    if output.stdout.is_empty() {
        return Err("ffmpeg returned no preview frame".into());
    }
    if output.stdout.len() % row != 0 {
        return Err("ffmpeg returned an unexpected frame size".into());
    }
    let height = output.stdout.len() / row;
    Ok(RawFrame {
        width: width as u32,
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
        self.dropped_frames = 0;
        self.scrubbing = false;
        self.proxy_status = crate::preview::ProxyStatus::Unknown;
        self.source_error = None;
        self.replace_frame_image(None, cx);
        self.preview_quality = PreviewQuality::Full;
        self.engine.set_preview_quality(PreviewQuality::Full);
        self.engine.load(&display);
        self.ensure_frame_poller(cx);
        self.export_status = "Loading…".into();

        let probe_path = display.clone();
        bg::run(
            cx,
            move || probe_meta(&probe_path),
            move |this, meta, cx| match meta {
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
                    this.engine.set_profile(SourceProfile {
                        identity: meta.identity,
                        path: display.clone(),
                        width: meta.w as u32,
                        height: meta.h as u32,
                        codec: meta.codec,
                        duration: meta.duration,
                    });
                    this.engine.set_range(this.start, this.end);
                    this.export_status = "Idle".into();
                    this.ensure_frame_poller(cx);
                }
                None => {
                    this.export_status = format!("Could not probe {display}");
                    this.source_error = Some(format!("Could not open {display}"));
                }
            },
        );
    }

    /// Ask the engine for a preview frame at `time`. Cheap to call from a click
    /// handler: the decode happens on the frame-source worker.
    pub(crate) fn request_frame(&mut self, time: f32, cx: &mut Context<Self>) {
        if !self.can_transport() {
            return;
        }
        self.current_time = time;
        self.engine.seek(time);
        self.ensure_frame_poller(cx);
    }

    pub(crate) fn toggle_mute(&mut self) {
        self.audio_muted = !self.audio_muted;
        self.engine.set_muted(self.audio_muted);
    }

    pub(crate) fn adjust_volume(&mut self, delta: f32) {
        self.volume = (self.volume + delta).clamp(0.0, 1.0);
        self.engine.set_volume(self.volume);
    }

    pub(crate) fn toggle_preview_quality(&mut self, cx: &mut Context<Self>) {
        self.preview_quality = match self.preview_quality {
            PreviewQuality::Full => PreviewQuality::Fast,
            PreviewQuality::Fast => PreviewQuality::Full,
        };
        self.engine.set_preview_quality(self.preview_quality);
        if !self.engine.is_playing() && self.can_transport() {
            self.request_frame(self.current_time, cx);
        }
    }

    pub(crate) fn pause_playback(&mut self, cx: &mut Context<Self>) {
        if self.engine.is_playing() {
            self.engine.pause();
            self.ensure_frame_poller(cx);
        }
    }

    pub(crate) fn stop_playback(&mut self, cx: &mut Context<Self>) {
        self.engine.stop();
        self.ensure_frame_poller(cx);
    }

    pub(crate) fn sync_range(&mut self) {
        self.engine.set_range(self.start, self.end);
    }

    pub(crate) fn toggle_loop(&mut self) {
        self.looping = !self.looping;
        self.engine.set_looping(self.looping);
    }

    pub(crate) fn cancel_proxy(&mut self, cx: &mut Context<Self>) {
        self.engine.cancel_proxy();
        self.ensure_frame_poller(cx);
    }

    pub(crate) fn can_transport(&self) -> bool {
        self.video_path.is_some()
            && self.source_error.is_none()
            && self.video_w > 0.0
            && self.video_h > 0.0
    }

    /// Toggle in-app playback of the selected range.
    pub(crate) fn toggle_playback(&mut self, cx: &mut Context<Self>) {
        if !self.can_transport() {
            return;
        }
        let starting = !self.engine.is_playing();
        if starting {
            self.engine.set_range(self.start, self.end);
            if self.video_w > 0.0 && self.video_h > 0.0 {
                self.engine.set_crop(self.crop);
            }
            self.dropped_frames = 0;
        }
        self.engine.toggle();
        self.ensure_frame_poller(cx);
    }

    /// Force a fresh decode at the current playhead (the Pull Frame action).
    pub(crate) fn refresh_frame(&mut self, cx: &mut Context<Self>) {
        if !self.can_transport() {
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
                                let was_playing = this.engine.is_playing();
                                let update = this.engine.tick();
                                let mut changed =
                                    previous != update.state || was_playing != update.playing;
                                if let crate::preview::PreviewState::Error(message) = &update.state
                                {
                                    if this.frame_image.is_none()
                                        && this.source_error.is_none()
                                        && update.position.abs() < 0.001
                                    {
                                        this.source_error = Some(message.clone());
                                        changed = true;
                                    }
                                }
                                if (this.current_time - update.position).abs() > f32::EPSILON {
                                    this.current_time = update.position;
                                    changed = true;
                                }
                                if update.dropped_frames > 0 {
                                    this.dropped_frames =
                                        this.dropped_frames.saturating_add(update.dropped_frames);
                                    changed = true;
                                }
                                if this.audio_status != update.audio {
                                    this.audio_status = update.audio.clone();
                                    changed = true;
                                }
                                if this.proxy_status != update.proxy {
                                    this.proxy_status = update.proxy.clone();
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
                                if !this.engine.wants_updates() {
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
        if self.source_error.is_some() {
            return;
        }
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

    /// Start dragging the playhead. Scrubbing uses fast, cached stills.
    pub(crate) fn begin_scrub(&mut self, x: f32, cx: &mut Context<Self>) {
        if !self.can_transport() {
            return;
        }
        self.scrubbing = true;
        if self.engine.is_playing() {
            self.engine.pause();
        }
        self.engine.set_scrubbing(true);
        self.scrub_to(x, cx);
    }

    pub(crate) fn scrub_to(&mut self, x: f32, cx: &mut Context<Self>) {
        if !self.scrubbing {
            return;
        }
        self.seek_timeline(x - TIMELINE_INSET);
        self.engine.seek(self.current_time);
        self.ensure_frame_poller(cx);
    }

    /// Release the playhead and settle on the full-quality frame.
    pub(crate) fn end_scrub(&mut self, cx: &mut Context<Self>) {
        if !self.scrubbing {
            return;
        }
        self.scrubbing = false;
        self.engine.set_scrubbing(false);
        self.request_frame(self.current_time, cx);
    }

    /// Jump the playhead and refresh the preview frame (Crop tab only, so
    /// scrubbing shortcuts do not spin up ffmpeg from other tabs).
    pub(crate) fn seek_to(&mut self, time: f32, cx: &mut Context<Self>) {
        if !self.can_transport() {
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
        let view = cx.entity();
        cx.spawn(move |_weak, async_cx: &mut gpui::AsyncApp| {
            let app = async_cx.clone();
            async move {
                // Let the click/key event return before opening the native sheet.
                gpui::Timer::after(Duration::from_millis(1)).await;
                let Some(handle) = rfd::AsyncFileDialog::new()
                    .add_filter("Video", &["mp4", "mov", "mkv"])
                    .pick_file()
                    .await
                else {
                    return;
                };
                let path = handle.path().to_path_buf();
                let _ = app.update(|cx| {
                    view.update(cx, |this, cx| {
                        this.open_video(path, cx);
                        cx.notify();
                    });
                });
            }
        })
        .detach();
    }

    pub(crate) fn pick_export_path(&mut self, cx: &mut Context<Self>) {
        if self.video_path.is_none() {
            return;
        }
        let view = cx.entity();
        cx.spawn(move |_weak, async_cx: &mut gpui::AsyncApp| {
            let app = async_cx.clone();
            async move {
                gpui::Timer::after(Duration::from_millis(1)).await;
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
                        this.start_export(cx, path);
                        cx.notify();
                    });
                });
            }
        })
        .detach();
    }

    pub(crate) fn begin_drag(&mut self, mode: DragMode, x: f32, y: f32, cx: &mut Context<Self>) {
        self.drag_mode = mode;
        self.drag_last = Some((x, y));
        if !matches!(mode, DragMode::TrimIn | DragMode::TrimOut | DragMode::None)
            && self.engine.is_playing()
        {
            self.engine.pause();
            self.ensure_frame_poller(cx);
        }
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
            self.engine.set_range(self.start, self.end);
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
        self.engine.set_crop(self.crop);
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
