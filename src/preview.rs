use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::model::CropRect;

/// Preview playback runs at a fixed rate; the wall clock decides which frame
/// is due, not how fast the decoder happens to produce frames.
pub(crate) const STREAM_FPS: f32 = 30.0;

/// How far ahead of the playhead a frame may sit before it is considered early
/// rather than due.
const STREAM_EPSILON: f32 = 0.5 / STREAM_FPS;

/// Bound on frames held ahead of the playhead. Beyond this the oldest frames
/// are dropped so a slow decoder cannot grow memory without limit.
const MAX_AHEAD: usize = 8;
pub(crate) const PREVIEW_FRAME_WIDTH: u32 = 640;
pub(crate) const PREVIEW_FRAME_HEIGHT: u32 = 360;

/// Still frames are cached at 100 ms resolution; scrubbing repeatedly over the
/// same moment should not decode it again.
const CACHE_TIME_STEP: f32 = 0.1;
const CACHE_BUDGET_BYTES: usize = 96 * 1024 * 1024;
/// Beyond this much difference between the audio clock and the wall clock,
/// restart the video stream instead of walking through a long backlog.
const AUDIO_HARD_RESYNC: f32 = 0.25;
/// How long playback waits for a prebuffer before falling back to silence.
const AUDIO_START_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreviewQuality {
    Full,
    Fast,
}

/// A decoded preview frame in BGRA byte order, ready for the UI to upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RawFrame {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) bgra: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FrameRequest {
    pub(crate) seq: u64,
    pub(crate) path: String,
    pub(crate) time: f32,
    pub(crate) quality: PreviewQuality,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StreamRequest {
    pub(crate) seq: u64,
    pub(crate) path: String,
    pub(crate) start: f32,
    pub(crate) end: f32,
    pub(crate) crop: Option<CropRect>,
    pub(crate) fps: f32,
    pub(crate) quality: PreviewQuality,
}

#[derive(Clone, Debug)]
pub(crate) struct FrameResult {
    pub(crate) seq: u64,
    pub(crate) time: f32,
    pub(crate) frame: Option<RawFrame>,
    pub(crate) error: Option<String>,
}

/// The decode side of the preview. Requests are cheap; results are polled.
pub(crate) trait FrameSource {
    /// Decode one full frame at a time (paused preview, scrubbing, Pull Frame).
    fn request_still(&mut self, request: FrameRequest);
    /// Start a playback session that produces frames continuously.
    fn start_stream(&mut self, request: StreamRequest);
    /// Stop the playback session if one is running.
    fn stop_stream(&mut self);
    fn poll(&mut self) -> Option<FrameResult>;
}

/// Monotonic time source. Injected so the engine can be tested without sleeps.
pub(crate) trait Clock {
    fn now(&self) -> Duration;
}

pub(crate) struct RealClock {
    start: Instant,
}

impl RealClock {
    pub(crate) fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}

impl Clock for RealClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AudioRequest {
    pub(crate) path: String,
    pub(crate) start: f32,
    pub(crate) end: f32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AudioStatus {
    /// No audio is expected. Playback runs on the wall clock.
    Silent,
    /// The sink is opening the device or filling its prebuffer.
    Starting,
    /// Audio is running; its position is the master clock.
    Playing,
    /// Audio could not start or failed. Playback falls back to silence.
    Unavailable(String),
}

/// The sound side of preview playback. The engine only needs a position and a
/// status; opening devices, decoding PCM and ring buffers live in the adapter.
pub(crate) trait AudioSink {
    /// Start a new session, replacing any session that is already running.
    fn start(&mut self, request: AudioRequest);
    fn stop(&mut self);
    fn position(&self) -> Option<f32>;
    fn set_muted(&mut self, muted: bool);
    fn set_volume(&mut self, volume: f32);
    fn status(&self) -> AudioStatus;
}

/// Used by tests that do not care about sound.
#[cfg(test)]
pub(crate) struct NullAudioSink;

#[cfg(test)]
impl AudioSink for NullAudioSink {
    fn start(&mut self, _request: AudioRequest) {}
    fn stop(&mut self) {}
    fn position(&self) -> Option<f32> {
        None
    }
    fn set_muted(&mut self, _muted: bool) {}
    fn set_volume(&mut self, _volume: f32) {}
    fn status(&self) -> AudioStatus {
        AudioStatus::Silent
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SourceProfile {
    /// Stable identity of the file: canonical path, size and modification time.
    pub(crate) identity: String,
    /// Path ffmpeg should open.
    pub(crate) path: String,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) codec: String,
    pub(crate) duration: f32,
}

impl SourceProfile {
    /// Conservative capability decision: 4K-class H.264 can play directly,
    /// while larger footage and 4K HEVC need a preview proxy.
    pub(crate) fn needs_proxy(&self) -> bool {
        let pixels = self.width as u64 * self.height as u64;
        pixels > 3840 * 2160 || (self.codec.eq_ignore_ascii_case("hevc") && pixels > 1920 * 1080)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProxyKey {
    pub(crate) identity: String,
    pub(crate) crop: Option<(i32, i32, i32, i32)>,
    pub(crate) in_ms: i64,
    pub(crate) out_ms: i64,
    pub(crate) preview_width: u32,
    pub(crate) preview_height: u32,
}

impl ProxyKey {
    pub(crate) fn stable_hash(&self) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let crop = self
            .crop
            .map(|(x, y, w, h)| format!("{x},{y},{w},{h}"))
            .unwrap_or_default();
        for byte in format!("{}|{}|{}|{}", self.identity, crop, self.in_ms, self.out_ms).bytes() {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
        hash
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ProxyRequest {
    pub(crate) path: String,
    pub(crate) in_point: f32,
    pub(crate) out_point: f32,
    pub(crate) crop: Option<CropRect>,
    pub(crate) key: ProxyKey,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProxyStatus {
    Unknown,
    NotNeeded,
    Required,
    Preparing { progress: u8 },
    Ready { path: String },
    Failed(String),
    Cancelled,
}

/// The build side of the proxy preview. Capability assessment is the engine's
/// job; this port only builds and reports.
pub(crate) trait ProxyBuilder {
    fn start(&mut self, request: ProxyRequest);
    fn cancel(&mut self);
    fn status(&self) -> ProxyStatus;
}

#[cfg(test)]
pub(crate) struct NullProxyBuilder;

#[cfg(test)]
impl ProxyBuilder for NullProxyBuilder {
    fn start(&mut self, _request: ProxyRequest) {}
    fn cancel(&mut self) {}
    fn status(&self) -> ProxyStatus {
        ProxyStatus::NotNeeded
    }
}

fn crop_key(crop: Option<CropRect>) -> Option<(i32, i32, i32, i32)> {
    crop.map(|crop| {
        (
            crop.x.round() as i32,
            crop.y.round() as i32,
            crop.w.round() as i32,
            crop.h.round() as i32,
        )
    })
}

#[derive(Clone, PartialEq, Eq)]
struct CacheKey {
    source: String,
    crop: Option<(i32, i32, i32, i32)>,
    quality: PreviewQuality,
    time_step: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PreviewState {
    Empty,
    Loading,
    Ready,
    Error(String),
}

pub(crate) struct PreviewUpdate {
    pub(crate) state: PreviewState,
    pub(crate) position: f32,
    pub(crate) frame: Option<Arc<RawFrame>>,
    pub(crate) playing: bool,
    /// Frames seen this tick that were already behind the playhead or behind a
    /// newer frame, plus frames dropped from the ahead buffer.
    pub(crate) dropped_frames: u32,
    pub(crate) audio: AudioStatus,
    pub(crate) proxy: ProxyStatus,
}

impl AudioStatus {
    pub(crate) fn label(&self) -> String {
        match self {
            AudioStatus::Silent => "Silent".into(),
            AudioStatus::Starting => "Starting…".into(),
            AudioStatus::Playing => "Playing".into(),
            AudioStatus::Unavailable(message) => message.clone(),
        }
    }
}

impl ProxyStatus {
    pub(crate) fn label(&self) -> String {
        match self {
            ProxyStatus::Unknown | ProxyStatus::NotNeeded => "Direct".into(),
            ProxyStatus::Required => "Proxy required".into(),
            ProxyStatus::Preparing { progress } => format!("Building preview {progress}%"),
            ProxyStatus::Ready { .. } => {
                format!("Proxy {}×{}", PREVIEW_FRAME_WIDTH, PREVIEW_FRAME_HEIGHT)
            }
            ProxyStatus::Failed(message) => message.clone(),
            ProxyStatus::Cancelled => "Direct (build cancelled)".into(),
        }
    }
}

impl PreviewQuality {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            PreviewQuality::Full => "Full",
            PreviewQuality::Fast => "Fast",
        }
    }
}

impl PreviewState {
    pub(crate) fn label(&self) -> String {
        match self {
            PreviewState::Empty => "No source".into(),
            PreviewState::Loading => "Loading…".into(),
            PreviewState::Ready => "Ready".into(),
            PreviewState::Error(message) => message.clone(),
        }
    }
}

/// A decode that never answers must not leave the preview saying "Loading"
/// forever.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// UI-agnostic preview state machine.
///
/// The engine owns which frame should be on screen and whether playback is
/// running; the UI only converts the frames it returns and sends commands.
pub(crate) struct PreviewEngine {
    clock: Box<dyn Clock>,
    source: Box<dyn FrameSource>,
    path: Option<String>,
    position: f32,
    range_start: f32,
    range_end: f32,
    crop: Option<CropRect>,
    playing: bool,
    looping: bool,
    play_from: f32,
    play_started_at: Option<Duration>,
    play_requested_at: Duration,
    audio: Box<dyn AudioSink>,
    audio_master: bool,
    audio_status: AudioStatus,
    profile: Option<SourceProfile>,
    proxy: Box<dyn ProxyBuilder>,
    proxy_required: bool,
    proxy_status: ProxyStatus,
    proxy_key: Option<ProxyKey>,
    proxy_path: Option<String>,
    ahead: VecDeque<(f32, Arc<RawFrame>)>,
    last_frame_time: Option<f32>,
    hold_position: bool,
    cropped_frame: bool,
    quality: PreviewQuality,
    scrubbing: bool,
    cache: VecDeque<(CacheKey, Arc<RawFrame>)>,
    cache_bytes: usize,
    cache_budget: usize,
    cache_delivery: Option<Arc<RawFrame>>,
    still_key: Option<CacheKey>,
    seq: u64,
    applied_seq: u64,
    pending: bool,
    requested_at: Option<Duration>,
    state: PreviewState,
    frame: Option<Arc<RawFrame>>,
}

impl PreviewEngine {
    fn with_ports_inner(
        clock: Box<dyn Clock>,
        source: Box<dyn FrameSource>,
        audio: Box<dyn AudioSink>,
        proxy: Box<dyn ProxyBuilder>,
        cache_budget: usize,
    ) -> Self {
        Self {
            clock,
            source,
            audio,
            path: None,
            position: 0.0,
            range_start: 0.0,
            range_end: 0.0,
            crop: None,
            playing: false,
            looping: false,
            play_from: 0.0,
            play_started_at: None,
            play_requested_at: Duration::ZERO,
            audio_master: false,
            audio_status: AudioStatus::Silent,
            profile: None,
            proxy,
            proxy_required: false,
            proxy_status: ProxyStatus::Unknown,
            proxy_key: None,
            proxy_path: None,
            ahead: VecDeque::new(),
            last_frame_time: None,
            hold_position: false,
            cropped_frame: false,
            quality: PreviewQuality::Full,
            scrubbing: false,
            cache: VecDeque::new(),
            cache_bytes: 0,
            cache_budget,
            cache_delivery: None,
            still_key: None,
            seq: 0,
            applied_seq: 0,
            pending: false,
            requested_at: None,
            state: PreviewState::Empty,
            frame: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_cache_budget(
        clock: Box<dyn Clock>,
        source: Box<dyn FrameSource>,
        cache_budget: usize,
    ) -> Self {
        Self::with_ports_inner(
            clock,
            source,
            Box::new(NullAudioSink),
            Box::new(NullProxyBuilder),
            cache_budget,
        )
    }

    #[cfg(test)]
    pub(crate) fn with_audio_sink(
        clock: Box<dyn Clock>,
        source: Box<dyn FrameSource>,
        audio: Box<dyn AudioSink>,
    ) -> Self {
        Self::with_ports_inner(
            clock,
            source,
            audio,
            Box::new(NullProxyBuilder),
            CACHE_BUDGET_BYTES,
        )
    }

    pub(crate) fn with_ports(
        clock: Box<dyn Clock>,
        source: Box<dyn FrameSource>,
        audio: Box<dyn AudioSink>,
        proxy: Box<dyn ProxyBuilder>,
    ) -> Self {
        Self::with_ports_inner(clock, source, audio, proxy, CACHE_BUDGET_BYTES)
    }

    pub(crate) fn load(&mut self, path: &str) {
        self.playing = false;
        self.clear_cache();
        self.source.stop_stream();
        self.audio.stop();
        self.audio_master = false;
        self.audio_status = self.audio.status();
        self.proxy.cancel();
        self.profile = None;
        self.proxy_required = false;
        self.proxy_status = ProxyStatus::Unknown;
        self.proxy_key = None;
        self.proxy_path = None;
        self.path = Some(path.to_string());
        self.position = 0.0;
        self.range_start = 0.0;
        self.range_end = 0.0;
        self.crop = None;
        self.ahead.clear();
        self.last_frame_time = None;
        self.hold_position = false;
        self.cropped_frame = false;
        self.frame = None;
        self.issue_request();
    }

    pub(crate) fn set_range(&mut self, start: f32, end: f32) {
        let start = start.max(0.0);
        let end = end.max(start);
        let changed =
            (self.range_start - start).abs() > 1e-4 || (self.range_end - end).abs() > 1e-4;
        self.range_start = start;
        self.range_end = end;
        if changed {
            self.clear_cache();
            self.invalidate_proxy();
        }
        self.clamp_playback_to_range();
    }

    fn clamp_playback_to_range(&mut self) {
        if !self.playing {
            return;
        }
        if self.position < self.range_start {
            self.position = self.range_start;
            self.restart_playback_source();
        }
        if self.position >= self.range_end {
            self.position = self.range_end;
            if self.looping {
                self.restart_at_in();
            } else {
                self.finish_playback();
            }
        }
    }

    pub(crate) fn set_crop(&mut self, crop: CropRect) {
        if self.playing {
            self.pause();
        }
        let changed = self.crop != Some(crop);
        if changed {
            self.clear_cache();
            self.invalidate_proxy();
        }
        self.crop = Some(crop);
    }

    pub(crate) fn set_profile(&mut self, profile: SourceProfile) {
        if self.profile.as_ref().map(|p| &p.identity) == Some(&profile.identity) {
            return;
        }
        self.proxy.cancel();
        self.clear_cache();
        self.proxy_path = None;
        self.proxy_key = None;
        self.proxy_required = profile.needs_proxy();
        self.proxy_status = if self.proxy_required {
            ProxyStatus::Required
        } else {
            ProxyStatus::NotNeeded
        };
        self.profile = Some(profile);
        if self.playing && self.proxy_required {
            self.start_proxy_build();
        }
    }

    pub(crate) fn cancel_proxy(&mut self) {
        if !matches!(self.proxy_status, ProxyStatus::Preparing { .. }) {
            return;
        }
        self.proxy.cancel();
        let was_using = self.proxy_path.take().is_some();
        self.proxy_key = None;
        self.proxy_status = self.proxy.status();
        if was_using && self.playing {
            self.restart_playback_source();
        }
    }

    fn invalidate_proxy(&mut self) {
        if !self.proxy_required {
            return;
        }
        let was_using = self.proxy_path.take().is_some();
        self.proxy.cancel();
        self.proxy_key = None;
        self.proxy_status = ProxyStatus::Required;
        if was_using && self.playing {
            self.restart_playback_source();
        }
        if self.playing && self.proxy_required {
            self.start_proxy_build();
        }
    }

    pub(crate) fn set_looping(&mut self, looping: bool) {
        self.looping = looping;
    }

    pub(crate) fn set_scrubbing(&mut self, scrubbing: bool) {
        self.scrubbing = scrubbing;
    }

    pub(crate) fn set_preview_quality(&mut self, quality: PreviewQuality) {
        if self.quality != quality {
            self.quality = quality;
            self.clear_cache();
            if self.playing {
                self.restart_playback_source();
            }
        }
    }

    pub(crate) fn set_muted(&mut self, muted: bool) {
        self.audio.set_muted(muted);
    }

    pub(crate) fn set_volume(&mut self, volume: f32) {
        self.audio.set_volume(volume.clamp(0.0, 1.0));
    }

    fn request_quality(&self) -> PreviewQuality {
        if self.scrubbing {
            PreviewQuality::Fast
        } else {
            self.quality
        }
    }

    fn cache_key(&self, time: f32, quality: PreviewQuality) -> CacheKey {
        CacheKey {
            source: self
                .profile
                .as_ref()
                .map(|profile| profile.identity.clone())
                .or_else(|| self.path.clone())
                .unwrap_or_default(),
            crop: crop_key(self.crop),
            quality,
            time_step: (time.max(0.0) / CACHE_TIME_STEP).round() as i64,
        }
    }

    fn clear_cache(&mut self) {
        self.cache.clear();
        self.cache_bytes = 0;
        self.cache_delivery = None;
    }

    fn cache_take(&mut self, key: &CacheKey) -> Option<Arc<RawFrame>> {
        let index = self.cache.iter().position(|(cached, _)| cached == key)?;
        let (key, frame) = self.cache.remove(index)?;
        self.cache.push_back((key, frame.clone()));
        Some(frame)
    }

    fn cache_put(&mut self, key: CacheKey, frame: Arc<RawFrame>) {
        let bytes = frame.bgra.len();
        if bytes > self.cache_budget {
            return;
        }
        if let Some(index) = self.cache.iter().position(|(cached, _)| cached == &key) {
            if let Some((_, old)) = self.cache.remove(index) {
                self.cache_bytes = self.cache_bytes.saturating_sub(old.bgra.len());
            }
        }
        self.cache_bytes += bytes;
        self.cache.push_back((key, frame));
        while self.cache_bytes > self.cache_budget {
            let Some((_, old)) = self.cache.pop_front() else {
                break;
            };
            self.cache_bytes = self.cache_bytes.saturating_sub(old.bgra.len());
        }
    }

    pub(crate) fn play(&mut self) {
        if self.playing || self.path.is_none() || self.range_end <= self.range_start {
            return;
        }
        if self.position < self.range_start || self.position >= self.range_end {
            self.position = self.range_start;
        }
        if self.proxy_required && self.proxy_status == ProxyStatus::Required {
            self.start_proxy_build();
        }
        self.playing = true;
        self.play_from = self.position;
        self.play_requested_at = self.clock.now();
        self.start_audio();
        self.cache_delivery = None;
        self.ahead.clear();
        self.last_frame_time = None;
        self.hold_position = false;
        self.pending = false;
        self.requested_at = None;
        self.issue_stream();
        self.state = if self.frame.is_some() {
            PreviewState::Ready
        } else {
            PreviewState::Loading
        };
    }

    pub(crate) fn pause(&mut self) {
        if !self.playing {
            return;
        }
        self.update_position(false);
        if self.position >= self.range_end {
            self.position = self.range_end;
            self.finish_playback();
            return;
        }
        self.playing = false;
        self.source.stop_stream();
        self.audio.stop();
        self.audio_master = false;
        self.audio_status = self.audio.status();
        self.cache_delivery = None;
        self.ahead.clear();
        self.last_frame_time = None;
        self.hold_position = false;
        self.issue_request();
    }

    pub(crate) fn toggle(&mut self) {
        if self.playing {
            self.pause();
        } else {
            self.play();
        }
    }

    pub(crate) fn seek(&mut self, time: f32) {
        if self.path.is_none() {
            return;
        }
        self.position = time.max(0.0);
        self.ahead.clear();
        self.last_frame_time = None;
        self.hold_position = false;
        self.cache_delivery = None;
        if self.playing {
            if self.position >= self.range_end {
                self.position = self.range_end;
                self.finish_playback();
                return;
            }
            self.source.stop_stream();
            self.play_from = self.position;
            self.play_requested_at = self.clock.now();
            self.ahead.clear();
            self.last_frame_time = None;
            self.start_audio();
            self.issue_stream();
            self.pending = false;
            self.requested_at = None;
            self.state = if self.frame.is_some() {
                PreviewState::Ready
            } else {
                PreviewState::Loading
            };
        } else {
            self.source.stop_stream();
            let key = self.cache_key(self.position, self.request_quality());
            if let Some(frame) = self.cache_take(&key) {
                // Invalidate any decode that was already in flight.
                if self.pending {
                    self.seq += 1;
                }
                self.pending = false;
                self.requested_at = None;
                self.applied_seq = self.seq;
                self.frame = Some(frame.clone());
                self.last_frame_time = Some(self.position);
                self.cropped_frame = false;
                self.state = PreviewState::Ready;
                self.cache_delivery = Some(frame);
            } else {
                self.issue_request();
            }
        }
    }

    /// Force a new decode for the current position (the Pull Frame action).
    /// While playing this pauses first, because a still is the full frame.
    pub(crate) fn refresh(&mut self) {
        if self.path.is_none() {
            return;
        }
        if self.playing {
            self.pause();
            return;
        }
        self.hold_position = false;
        self.cache_delivery = None;
        self.issue_request_with_quality(self.position, PreviewQuality::Full);
    }

    fn start_audio(&mut self) {
        let Some((path, _, offset)) = self.playback_source() else {
            return;
        };
        self.audio.start(AudioRequest {
            path,
            start: (self.position - offset).max(0.0),
            end: (self.range_end - offset).max(0.0),
        });
        self.audio_status = self.audio.status();
        self.audio_master = self.audio_status == AudioStatus::Playing;
        self.play_started_at = match self.audio_status {
            AudioStatus::Starting => None,
            _ => Some(self.play_requested_at),
        };
    }

    fn update_position(&mut self, allow_resync: bool) {
        if !self.playing {
            return;
        }
        let now = self.clock.now();
        let status = self.audio.status();
        self.audio_status = status.clone();

        if self.play_started_at.is_none() {
            match status {
                AudioStatus::Starting => {
                    if now.saturating_sub(self.play_requested_at) >= AUDIO_START_TIMEOUT {
                        self.audio.stop();
                        self.audio_status = AudioStatus::Unavailable("Audio unavailable".into());
                        self.audio_master = false;
                        self.play_started_at = Some(now);
                        self.play_from = self.position;
                    }
                }
                AudioStatus::Playing => {
                    self.audio_master = true;
                    self.play_started_at = Some(now);
                    self.play_from = self.position;
                }
                _ => {
                    self.audio_master = false;
                    self.play_started_at = Some(now);
                    self.play_from = self.position;
                }
            }
            return;
        }

        let started = self.play_started_at.unwrap_or(now);
        let wall = self.play_from + now.saturating_sub(started).as_secs_f32();
        if self.audio_master && status == AudioStatus::Playing {
            if let Some(audio_position) = self.audio.position() {
                if (audio_position - wall).abs() > AUDIO_HARD_RESYNC && allow_resync {
                    self.hard_resync(audio_position);
                    return;
                }
                self.position = audio_position.max(0.0);
                return;
            }
        } else if self.audio_master {
            // Audio was the master and has now stopped or failed. Pause with
            // the last frame visible instead of silently drifting apart.
            self.audio_master = false;
            self.playing = false;
            self.source.stop_stream();
            self.audio.stop();
            self.ahead.clear();
            self.position = wall;
            self.state = PreviewState::Error(match status {
                AudioStatus::Unavailable(message) => message,
                _ => "Audio playback stopped".into(),
            });
            return;
        }
        self.position = wall;
    }

    fn hard_resync(&mut self, audio_position: f32) {
        let now = self.clock.now();
        self.position = audio_position.max(0.0);
        self.play_from = self.position;
        self.play_started_at = Some(now);
        self.ahead.clear();
        self.last_frame_time = None;
        self.cache_delivery = None;
        self.source.stop_stream();
        self.issue_stream();
    }

    fn issue_stream(&mut self) {
        let Some((path, crop, offset)) = self.playback_source() else {
            return;
        };
        self.seq += 1;
        self.source.start_stream(StreamRequest {
            seq: self.seq,
            path,
            start: (self.position - offset).max(0.0),
            end: (self.range_end - offset).max(0.0),
            crop,
            fps: STREAM_FPS,
            quality: self.request_quality(),
        });
    }

    /// Returns the path to play, the crop filter to apply, and the source-time
    /// offset of the file's local zero. A proxy starts at the In point, so its
    /// zero is `in_ms`; the original source starts at zero.
    fn playback_source(&self) -> Option<(String, Option<CropRect>, f32)> {
        if let Some(proxy) = &self.proxy_path {
            let offset = self
                .proxy_key
                .as_ref()
                .map(|key| key.in_ms as f32 / 1000.0)
                .unwrap_or(0.0);
            return Some((proxy.clone(), None, offset));
        }
        self.path.clone().map(|path| (path, self.crop, 0.0))
    }

    fn start_proxy_build(&mut self) {
        let Some(profile) = self.profile.clone() else {
            return;
        };
        if self.range_end <= self.range_start {
            return;
        }
        let key = ProxyKey {
            identity: profile.identity,
            crop: crop_key(self.crop),
            in_ms: (self.range_start.max(0.0) * 1000.0).round() as i64,
            out_ms: (self.range_end.max(0.0) * 1000.0).round() as i64,
            preview_width: PREVIEW_FRAME_WIDTH,
            preview_height: PREVIEW_FRAME_HEIGHT,
        };
        if self.proxy_key.as_ref() == Some(&key) {
            return;
        }
        self.proxy.start(ProxyRequest {
            path: profile.path,
            in_point: self.range_start,
            out_point: self.range_end,
            crop: self.crop,
            key: key.clone(),
        });
        self.proxy_key = Some(key);
        self.proxy_status = self.proxy.status();
        if let ProxyStatus::Ready { path } = &self.proxy_status {
            self.proxy_path = Some(path.clone());
        }
    }

    fn restart_playback_source(&mut self) {
        if !self.playing {
            return;
        }
        self.source.stop_stream();
        self.ahead.clear();
        self.last_frame_time = None;
        self.cache_delivery = None;
        self.play_from = self.position;
        self.play_requested_at = self.clock.now();
        self.start_audio();
        self.issue_stream();
    }

    fn refresh_proxy_status(&mut self) {
        if !self.proxy_required || self.proxy_key.is_none() {
            return;
        }
        let status = self.proxy.status();
        if status == self.proxy_status {
            if let ProxyStatus::Ready { path } = &status {
                if self.proxy_path.as_deref() != Some(path.as_str()) {
                    self.proxy_path = Some(path.clone());
                    if self.playing {
                        self.restart_playback_source();
                    }
                }
            }
            return;
        }
        match &status {
            ProxyStatus::Ready { path } => {
                let path = path.clone();
                let changed = self.proxy_path.as_deref() != Some(path.as_str());
                self.proxy_path = Some(path);
                self.proxy_status = status;
                if changed && self.playing {
                    self.restart_playback_source();
                }
            }
            ProxyStatus::Preparing { .. } => {
                self.proxy_status = status;
            }
            ProxyStatus::Failed(_) | ProxyStatus::Cancelled => {
                let was_using = self.proxy_path.take().is_some();
                self.proxy_status = status;
                self.proxy_key = None;
                if was_using && self.playing {
                    self.restart_playback_source();
                }
            }
            _ => {
                self.proxy_status = status;
            }
        }
    }

    pub(crate) fn stop(&mut self) {
        if self.path.is_none() {
            return;
        }
        self.playing = false;
        self.source.stop_stream();
        self.audio.stop();
        self.audio_master = false;
        self.audio_status = self.audio.status();
        self.ahead.clear();
        self.last_frame_time = None;
        self.cache_delivery = None;
        self.position = self.range_start;
        self.issue_request();
    }

    fn restart_at_in(&mut self) {
        self.position = self.range_start;
        self.play_from = self.position;
        self.play_requested_at = self.clock.now();
        self.start_audio();
        self.ahead.clear();
        self.last_frame_time = None;
        self.cache_delivery = None;
        self.source.stop_stream();
        self.issue_stream();
        self.state = if self.frame.is_some() {
            PreviewState::Ready
        } else {
            PreviewState::Loading
        };
    }

    fn finish_playback(&mut self) {
        self.playing = false;
        self.source.stop_stream();
        self.audio.stop();
        self.audio_master = false;
        self.audio_status = self.audio.status();
        self.cache_delivery = None;
        self.ahead.clear();
        self.last_frame_time = None;
        // The last frame of a file is often slightly before its duration, so
        // a still requested exactly at Out can come back empty. Keep the
        // playhead on Out but decode a frame just before it.
        self.hold_position = true;
        let still_time = (self.range_end - 0.1).max(self.range_start);
        self.issue_request_at(still_time);
    }

    fn issue_request(&mut self) {
        let time = self.position;
        self.issue_request_at(time);
    }

    fn issue_request_at(&mut self, time: f32) {
        self.issue_request_with_quality(time, self.request_quality());
    }

    fn issue_request_with_quality(&mut self, time: f32, quality: PreviewQuality) {
        let Some(path) = self.path.clone() else {
            return;
        };
        self.seq += 1;
        self.pending = true;
        self.requested_at = Some(self.clock.now());
        self.state = PreviewState::Loading;
        self.still_key = Some(self.cache_key(time, quality));
        self.source.request_still(FrameRequest {
            seq: self.seq,
            path,
            time,
            quality,
        });
    }

    pub(crate) fn tick(&mut self) -> PreviewUpdate {
        self.refresh_proxy_status();
        let mut dropped = 0;
        if self.playing {
            self.update_position(true);
            if self.position >= self.range_end {
                self.position = self.range_end;
                if self.looping {
                    self.restart_at_in();
                } else {
                    self.finish_playback();
                }
            }
        }
        let mut delivered = self.drain_results(&mut dropped);
        if delivered.is_none() {
            delivered = self.cache_delivery.take();
        }
        if self.playing {
            if let Some(frame) = self.take_ready_frame(&mut dropped) {
                delivered = Some(frame);
            }
        }
        if self.pending {
            let expired = self
                .requested_at
                .map(|at| self.clock.now().saturating_sub(at) >= REQUEST_TIMEOUT)
                .unwrap_or(false);
            if expired {
                // Keep a late answer from landing after the timeout.
                self.applied_seq = self.seq;
                self.pending = false;
                self.requested_at = None;
                self.state = PreviewState::Error("Preview request timed out".into());
            }
        }
        PreviewUpdate {
            state: self.state.clone(),
            position: self.position,
            frame: delivered,
            playing: self.playing,
            dropped_frames: dropped,
            audio: self.audio_status.clone(),
            proxy: self.proxy_status.clone(),
        }
    }

    fn drain_results(&mut self, dropped: &mut u32) -> Option<Arc<RawFrame>> {
        let mut delivered = None;
        while let Some(result) = self.source.poll() {
            if result.seq != self.seq {
                continue;
            }
            if !self.playing && result.seq <= self.applied_seq {
                continue;
            }
            if let Some(error) = result.error {
                self.pending = false;
                self.requested_at = None;
                self.applied_seq = result.seq;
                if self.playing {
                    self.playing = false;
                    self.source.stop_stream();
                    self.audio.stop();
                    self.audio_master = false;
                    self.audio_status = self.audio.status();
                    self.ahead.clear();
                }
                self.state = PreviewState::Error(error);
                continue;
            }
            let Some(frame) = result.frame else {
                self.pending = false;
                self.requested_at = None;
                self.applied_seq = result.seq;
                if self.playing {
                    self.playing = false;
                    self.source.stop_stream();
                    self.audio.stop();
                    self.audio_master = false;
                    self.audio_status = self.audio.status();
                    self.ahead.clear();
                }
                self.state = PreviewState::Error("No preview frame was returned".into());
                continue;
            };
            let frame = Arc::new(frame);
            if self.playing {
                self.ahead.push_back((result.time, frame));
                while self.ahead.len() > MAX_AHEAD {
                    self.ahead.pop_front();
                    *dropped += 1;
                }
            } else {
                self.pending = false;
                self.requested_at = None;
                self.applied_seq = result.seq;
                if !self.hold_position {
                    self.position = result.time.max(0.0);
                }
                self.hold_position = false;
                self.cropped_frame = false;
                self.last_frame_time = Some(result.time);
                self.frame = Some(frame.clone());
                self.state = PreviewState::Ready;
                if let Some(key) = self.still_key.clone() {
                    self.cache_put(key, frame.clone());
                }
                delivered = Some(frame);
            }
        }
        delivered
    }

    fn take_ready_frame(&mut self, dropped: &mut u32) -> Option<Arc<RawFrame>> {
        let mut best: Option<(f32, Arc<RawFrame>)> = None;
        let mut later = VecDeque::new();
        while let Some((time, frame)) = self.ahead.pop_front() {
            if time <= self.position + STREAM_EPSILON {
                match &best {
                    None => best = Some((time, frame)),
                    Some((best_time, _)) if time > *best_time => {
                        *dropped += 1;
                        best = Some((time, frame));
                    }
                    Some(_) => *dropped += 1,
                }
            } else {
                later.push_back((time, frame));
            }
        }
        self.ahead = later;
        let (time, frame) = best?;
        if let Some(last) = self.last_frame_time {
            if time <= last + STREAM_EPSILON {
                *dropped += 1;
                return None;
            }
        }
        self.last_frame_time = Some(time);
        self.cropped_frame = true;
        self.frame = Some(frame.clone());
        self.state = PreviewState::Ready;
        Some(frame)
    }

    pub(crate) fn state(&self) -> &PreviewState {
        &self.state
    }

    pub(crate) fn is_playing(&self) -> bool {
        self.playing
    }

    /// True while the displayed frame is a playback frame with the crop
    /// already baked in. The crop overlay only makes sense on a full frame.
    pub(crate) fn is_frame_cropped(&self) -> bool {
        self.cropped_frame
    }

    pub(crate) fn wants_updates(&self) -> bool {
        self.playing || self.pending || matches!(self.proxy_status, ProxyStatus::Preparing { .. })
    }

    #[cfg(test)]
    pub(crate) fn proxy_key(&self) -> Option<&ProxyKey> {
        self.proxy_key.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn current_frame(&self) -> Option<&RawFrame> {
        self.frame.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct ScriptedState {
        requests: Vec<FrameRequest>,
        streams: Vec<StreamRequest>,
        stops: usize,
        results: VecDeque<FrameResult>,
    }

    struct AudioScript {
        starts: Vec<AudioRequest>,
        stops: usize,
        muted: Vec<bool>,
        volumes: Vec<f32>,
        status: AudioStatus,
        position: Option<f32>,
    }

    impl Default for AudioScript {
        fn default() -> Self {
            Self {
                starts: Vec::new(),
                stops: 0,
                muted: Vec::new(),
                volumes: Vec::new(),
                status: AudioStatus::Silent,
                position: None,
            }
        }
    }

    struct ScriptedAudio {
        shared: Arc<Mutex<AudioScript>>,
    }

    impl AudioSink for ScriptedAudio {
        fn start(&mut self, request: AudioRequest) {
            let mut audio = self.shared.lock().unwrap();
            audio.position = Some(request.start);
            audio.starts.push(request);
        }

        fn stop(&mut self) {
            self.shared.lock().unwrap().stops += 1;
        }

        fn position(&self) -> Option<f32> {
            self.shared.lock().unwrap().position
        }

        fn set_muted(&mut self, muted: bool) {
            self.shared.lock().unwrap().muted.push(muted);
        }

        fn set_volume(&mut self, volume: f32) {
            self.shared.lock().unwrap().volumes.push(volume);
        }

        fn status(&self) -> AudioStatus {
            self.shared.lock().unwrap().status.clone()
        }
    }

    struct ScriptedSource {
        shared: Arc<Mutex<ScriptedState>>,
    }

    impl FrameSource for ScriptedSource {
        fn request_still(&mut self, request: FrameRequest) {
            self.shared.lock().unwrap().requests.push(request);
        }

        fn start_stream(&mut self, request: StreamRequest) {
            self.shared.lock().unwrap().streams.push(request);
        }

        fn stop_stream(&mut self) {
            self.shared.lock().unwrap().stops += 1;
        }

        fn poll(&mut self) -> Option<FrameResult> {
            self.shared.lock().unwrap().results.pop_front()
        }
    }

    struct ManualClock {
        now: Arc<Mutex<Duration>>,
    }

    impl Clock for ManualClock {
        fn now(&self) -> Duration {
            *self.now.lock().unwrap()
        }
    }

    type EngineParts = (
        PreviewEngine,
        Arc<Mutex<ScriptedState>>,
        Arc<Mutex<Duration>>,
    );

    type AudioEngineParts = (
        PreviewEngine,
        Arc<Mutex<ScriptedState>>,
        Arc<Mutex<AudioScript>>,
        Arc<Mutex<Duration>>,
    );

    type ProxyEngineParts = (
        PreviewEngine,
        Arc<Mutex<ScriptedState>>,
        Arc<Mutex<ProxyScript>>,
        Arc<Mutex<Duration>>,
    );

    fn engine() -> EngineParts {
        engine_with_budget(CACHE_BUDGET_BYTES)
    }

    struct ProxyScript {
        starts: Vec<ProxyRequest>,
        cancels: usize,
        status: ProxyStatus,
        ready_on_start: Option<String>,
    }

    impl Default for ProxyScript {
        fn default() -> Self {
            Self {
                starts: Vec::new(),
                cancels: 0,
                status: ProxyStatus::Unknown,
                ready_on_start: None,
            }
        }
    }

    struct ScriptedProxy {
        shared: Arc<Mutex<ProxyScript>>,
    }

    impl ProxyBuilder for ScriptedProxy {
        fn start(&mut self, request: ProxyRequest) {
            let mut proxy = self.shared.lock().unwrap();
            proxy.starts.push(request);
            proxy.status = match &proxy.ready_on_start {
                Some(path) => ProxyStatus::Ready { path: path.clone() },
                None => ProxyStatus::Preparing { progress: 0 },
            };
        }

        fn cancel(&mut self) {
            let mut proxy = self.shared.lock().unwrap();
            proxy.cancels += 1;
            proxy.status = ProxyStatus::Cancelled;
        }

        fn status(&self) -> ProxyStatus {
            self.shared.lock().unwrap().status.clone()
        }
    }

    fn engine_with_budget(cache_budget: usize) -> EngineParts {
        let script = Arc::new(Mutex::new(ScriptedState::default()));
        let now = Arc::new(Mutex::new(Duration::ZERO));
        let engine = PreviewEngine::with_cache_budget(
            Box::new(ManualClock { now: now.clone() }),
            Box::new(ScriptedSource {
                shared: script.clone(),
            }),
            cache_budget,
        );
        (engine, script, now)
    }

    fn engine_with_audio(status: AudioStatus) -> AudioEngineParts {
        let script = Arc::new(Mutex::new(ScriptedState::default()));
        let audio = Arc::new(Mutex::new(AudioScript {
            status,
            ..AudioScript::default()
        }));
        let now = Arc::new(Mutex::new(Duration::ZERO));
        let engine = PreviewEngine::with_audio_sink(
            Box::new(ManualClock { now: now.clone() }),
            Box::new(ScriptedSource {
                shared: script.clone(),
            }),
            Box::new(ScriptedAudio {
                shared: audio.clone(),
            }),
        );
        (engine, script, audio, now)
    }

    fn engine_with_proxy() -> ProxyEngineParts {
        let script = Arc::new(Mutex::new(ScriptedState::default()));
        let proxy = Arc::new(Mutex::new(ProxyScript::default()));
        let now = Arc::new(Mutex::new(Duration::ZERO));
        let engine = PreviewEngine::with_ports(
            Box::new(ManualClock { now: now.clone() }),
            Box::new(ScriptedSource {
                shared: script.clone(),
            }),
            Box::new(NullAudioSink),
            Box::new(ScriptedProxy {
                shared: proxy.clone(),
            }),
        );
        (engine, script, proxy, now)
    }

    type ProxyAudioEngineParts = (
        PreviewEngine,
        Arc<Mutex<ScriptedState>>,
        Arc<Mutex<ProxyScript>>,
        Arc<Mutex<AudioScript>>,
        Arc<Mutex<Duration>>,
    );

    fn engine_with_proxy_audio() -> ProxyAudioEngineParts {
        let script = Arc::new(Mutex::new(ScriptedState::default()));
        let proxy = Arc::new(Mutex::new(ProxyScript::default()));
        let audio = Arc::new(Mutex::new(AudioScript::default()));
        let now = Arc::new(Mutex::new(Duration::ZERO));
        let engine = PreviewEngine::with_ports(
            Box::new(ManualClock { now: now.clone() }),
            Box::new(ScriptedSource {
                shared: script.clone(),
            }),
            Box::new(ScriptedAudio {
                shared: audio.clone(),
            }),
            Box::new(ScriptedProxy {
                shared: proxy.clone(),
            }),
        );
        (engine, script, proxy, audio, now)
    }

    fn profile(width: u32, height: u32, codec: &str, identity: &str) -> SourceProfile {
        SourceProfile {
            identity: identity.to_string(),
            path: "match.mp4".into(),
            width,
            height,
            codec: codec.to_string(),
            duration: 10.0,
        }
    }

    fn set_proxy_status(proxy: &Arc<Mutex<ProxyScript>>, status: ProxyStatus) {
        proxy.lock().unwrap().status = status;
    }

    fn ready_on_start(proxy: &Arc<Mutex<ProxyScript>>, path: &str) {
        proxy.lock().unwrap().ready_on_start = Some(path.to_string());
    }

    fn set_audio_position(audio: &Arc<Mutex<AudioScript>>, position: f32) {
        audio.lock().unwrap().position = Some(position);
    }

    fn set_audio_status(audio: &Arc<Mutex<AudioScript>>, status: AudioStatus) {
        audio.lock().unwrap().status = status;
    }

    fn requests(script: &Arc<Mutex<ScriptedState>>) -> Vec<FrameRequest> {
        script.lock().unwrap().requests.clone()
    }

    fn streams(script: &Arc<Mutex<ScriptedState>>) -> Vec<StreamRequest> {
        script.lock().unwrap().streams.clone()
    }

    fn stop_count(script: &Arc<Mutex<ScriptedState>>) -> usize {
        script.lock().unwrap().stops
    }

    fn push(script: &Arc<Mutex<ScriptedState>>, result: FrameResult) {
        script.lock().unwrap().results.push_back(result);
    }

    fn frame_result(seq: u64, time: f32, tag: u8) -> FrameResult {
        FrameResult {
            seq,
            time,
            frame: Some(RawFrame {
                width: 1,
                height: 1,
                bgra: vec![tag, 0, 0, 255],
            }),
            error: None,
        }
    }

    fn error_result(seq: u64, time: f32, message: &str) -> FrameResult {
        FrameResult {
            seq,
            time,
            frame: None,
            error: Some(message.to_string()),
        }
    }

    fn tag(update: &PreviewUpdate) -> Option<u8> {
        update.frame.as_ref().map(|frame| frame.bgra[0])
    }

    fn approx(left: f32, right: f32) {
        assert!((left - right).abs() < 1e-4, "expected {right}, got {left}");
    }

    #[test]
    fn empty_engine_reports_empty_state() {
        let (mut engine, _script, _now) = engine();

        let update = engine.tick();

        assert_eq!(update.state, PreviewState::Empty);
        assert_eq!(update.position, 0.0);
        assert!(!update.playing);
        assert!(update.frame.is_none());
    }

    #[test]
    fn loading_a_source_requests_the_first_frame() {
        let (mut engine, script, _now) = engine();

        engine.load("match.mp4");

        let requests = requests(&script);
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0],
            FrameRequest {
                seq: 1,
                path: "match.mp4".into(),
                time: 0.0,
                quality: PreviewQuality::Full,
            }
        );
        assert_eq!(engine.state(), &PreviewState::Loading);
    }

    #[test]
    fn a_delivered_frame_becomes_the_current_frame() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        assert_eq!(engine.tick().state, PreviewState::Loading);

        push(&script, frame_result(1, 0.0, 7));
        let update = engine.tick();

        assert_eq!(update.state, PreviewState::Ready);
        assert_eq!(update.position, 0.0);
        assert_eq!(tag(&update), Some(7));
        assert_eq!(engine.current_frame().map(|frame| frame.bgra[0]), Some(7));
    }

    #[test]
    fn seek_requests_the_new_position() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");

        engine.seek(12.5);

        let requests = requests(&script);
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].seq, 2);
        assert_eq!(requests[1].time, 12.5);
        assert_eq!(engine.tick().position, 12.5);

        push(&script, frame_result(2, 12.5, 9));
        let update = engine.tick();
        assert_eq!(update.state, PreviewState::Ready);
        assert_eq!(tag(&update), Some(9));
        assert_eq!(update.position, 12.5);
    }

    #[test]
    fn a_superseded_result_is_ignored() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.seek(1.0);
        engine.seek(2.0);

        push(&script, frame_result(2, 1.0, 2));
        let update = engine.tick();

        assert_eq!(update.state, PreviewState::Loading);
        assert!(update.frame.is_none());
        assert_eq!(update.position, 2.0);
        assert!(engine.current_frame().is_none());

        push(&script, frame_result(3, 2.0, 3));
        let update = engine.tick();
        assert_eq!(update.state, PreviewState::Ready);
        assert_eq!(tag(&update), Some(3));
    }

    #[test]
    fn the_newest_requested_result_wins_when_several_are_ready() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.seek(2.0);

        push(&script, frame_result(2, 2.0, 2));
        push(&script, frame_result(1, 0.0, 1));
        let update = engine.tick();

        assert_eq!(update.state, PreviewState::Ready);
        assert_eq!(tag(&update), Some(2));
        assert_eq!(update.position, 2.0);
    }

    #[test]
    fn refresh_reissues_the_request_for_the_same_position() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        push(&script, frame_result(1, 0.0, 1));
        assert_eq!(tag(&engine.tick()), Some(1));

        engine.refresh();

        let requests = requests(&script);
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].seq, 2);
        assert_eq!(requests[1].time, 0.0);

        push(&script, frame_result(2, 0.0, 4));
        assert_eq!(tag(&engine.tick()), Some(4));
    }

    #[test]
    fn a_failed_request_reports_an_error_and_keeps_the_last_frame() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        push(&script, frame_result(1, 0.0, 5));
        assert_eq!(engine.tick().state, PreviewState::Ready);

        engine.seek(3.0);
        push(&script, error_result(2, 3.0, "decode failed"));
        let update = engine.tick();

        assert_eq!(update.state, PreviewState::Error("decode failed".into()));
        assert!(update.frame.is_none());
        assert_eq!(engine.current_frame().map(|frame| frame.bgra[0]), Some(5));
        assert_eq!(update.position, 3.0);
    }

    #[test]
    fn loading_a_new_source_resets_the_frame_and_ignores_stale_results() {
        let (mut engine, script, _now) = engine();
        engine.load("first.mp4");
        push(&script, frame_result(1, 0.0, 1));
        assert_eq!(tag(&engine.tick()), Some(1));

        engine.load("second.mp4");
        assert_eq!(engine.state(), &PreviewState::Loading);
        assert!(engine.current_frame().is_none());
        assert_eq!(engine.tick().position, 0.0);

        let requests = requests(&script);
        assert_eq!(requests.last().unwrap().path, "second.mp4");
        assert_eq!(requests.last().unwrap().time, 0.0);

        push(&script, frame_result(1, 0.0, 8));
        assert_eq!(engine.tick().state, PreviewState::Loading);

        push(&script, frame_result(2, 0.0, 6));
        let update = engine.tick();
        assert_eq!(update.state, PreviewState::Ready);
        assert_eq!(tag(&update), Some(6));
    }

    #[test]
    fn a_stalled_request_times_out() {
        let (mut engine, script, now) = engine();
        engine.load("match.mp4");

        *now.lock().unwrap() = REQUEST_TIMEOUT + Duration::from_millis(1);
        let update = engine.tick();

        assert_eq!(
            update.state,
            PreviewState::Error("Preview request timed out".into())
        );
        assert!(!engine.wants_updates());

        // A late answer for the abandoned request must not replace the error.
        push(&script, frame_result(1, 0.0, 3));
        let update = engine.tick();
        assert_eq!(
            update.state,
            PreviewState::Error("Preview request timed out".into())
        );
        assert!(update.frame.is_none());
    }

    // ---- playback ------------------------------------------------------

    #[test]
    fn play_requests_the_selected_range_and_crop() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.set_range(1.0, 3.0);
        engine.set_crop(CropRect {
            x: 10.0,
            y: 20.0,
            w: 640.0,
            h: 360.0,
        });
        engine.seek(1.0);

        engine.play();

        let streams = streams(&script);
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].path, "match.mp4");
        assert_eq!(streams[0].start, 1.0);
        assert_eq!(streams[0].end, 3.0);
        assert_eq!(
            streams[0].crop,
            Some(CropRect {
                x: 10.0,
                y: 20.0,
                w: 640.0,
                h: 360.0,
            })
        );
        assert!(engine.is_playing());
        assert!(engine.wants_updates());
    }

    #[test]
    fn play_advances_with_the_clock_and_stops_at_out() {
        let (mut engine, script, now) = engine();
        engine.load("match.mp4");
        engine.set_range(1.0, 3.0);
        engine.seek(1.0);
        engine.play();

        *now.lock().unwrap() = Duration::from_millis(1500);
        let update = engine.tick();
        assert!(update.playing);
        approx(update.position, 2.5);

        *now.lock().unwrap() = Duration::from_secs(3);
        let update = engine.tick();
        assert!(!update.playing);
        approx(update.position, 3.0);
        assert!(stop_count(&script) >= 1);
        let pause_request = requests(&script).last().unwrap().clone();
        approx(pause_request.time, 2.9);

        // The still is decoded just before Out, but the playhead stays on Out.
        push(
            &script,
            frame_result(pause_request.seq, pause_request.time, 4),
        );
        let update = engine.tick();
        approx(update.position, 3.0);
        assert_eq!(tag(&update), Some(4));
    }

    #[test]
    fn pause_holds_the_position_and_resume_continues() {
        let (mut engine, script, now) = engine();
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);
        engine.seek(2.0);
        engine.play();

        *now.lock().unwrap() = Duration::from_secs(1);
        assert!(engine.tick().playing);
        engine.pause();
        assert!(!engine.is_playing());

        *now.lock().unwrap() = Duration::from_secs(5);
        let paused = engine.tick();
        approx(paused.position, 3.0);
        assert!(!paused.playing);

        engine.play();
        *now.lock().unwrap() = Duration::from_millis(5500);
        let resumed = engine.tick();
        approx(resumed.position, 3.5);
        assert!(resumed.playing);

        let starts: Vec<f32> = streams(&script).iter().map(|s| s.start).collect();
        assert_eq!(starts, vec![2.0, 3.0]);
    }

    #[test]
    fn newest_ready_frame_wins_and_older_frames_are_dropped() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);
        engine.seek(1.0);
        engine.play();
        let stream_seq = streams(&script)[0].seq;

        push(&script, frame_result(stream_seq, 0.90, 1));
        push(&script, frame_result(stream_seq, 0.95, 2));
        push(&script, frame_result(stream_seq, 1.00, 3));
        let update = engine.tick();

        assert_eq!(tag(&update), Some(3));
        assert_eq!(update.dropped_frames, 2);
        assert!(update.playing);
    }

    #[test]
    fn a_frame_behind_the_last_displayed_frame_is_dropped() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);
        engine.seek(1.0);
        engine.play();
        let stream_seq = streams(&script)[0].seq;

        push(&script, frame_result(stream_seq, 1.0, 3));
        assert_eq!(tag(&engine.tick()), Some(3));

        push(&script, frame_result(stream_seq, 0.95, 4));
        let update = engine.tick();

        assert!(update.frame.is_none());
        assert_eq!(update.dropped_frames, 1);
        assert_eq!(engine.current_frame().map(|frame| frame.bgra[0]), Some(3));
    }

    #[test]
    fn an_underrun_keeps_the_last_frame_and_keeps_the_clock_moving() {
        let (mut engine, script, now) = engine();
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);
        engine.seek(1.0);
        engine.play();
        let stream_seq = streams(&script)[0].seq;
        push(&script, frame_result(stream_seq, 1.0, 3));
        assert_eq!(tag(&engine.tick()), Some(3));

        *now.lock().unwrap() = Duration::from_millis(500);
        let update = engine.tick();

        assert!(update.frame.is_none());
        approx(update.position, 1.5);
        assert!(update.playing);
        assert_eq!(engine.current_frame().map(|frame| frame.bgra[0]), Some(3));
    }

    #[test]
    fn seek_while_playing_restarts_the_stream() {
        let (mut engine, script, now) = engine();
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);
        engine.seek(1.0);
        engine.play();

        *now.lock().unwrap() = Duration::from_secs(1);
        engine.tick();
        let stops_before = stop_count(&script);

        engine.seek(5.0);

        let streams = streams(&script);
        assert_eq!(streams.len(), 2);
        assert_eq!(streams[1].start, 5.0);
        assert!(stop_count(&script) > stops_before);
        assert!(engine.is_playing());

        *now.lock().unwrap() = Duration::from_millis(1500);
        approx(engine.tick().position, 5.5);
    }

    #[test]
    fn seek_while_paused_requests_a_still_without_playing() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);

        engine.seek(2.0);
        engine.seek(4.0);

        assert!(!engine.is_playing());
        assert!(streams(&script).is_empty());
        assert_eq!(requests(&script).last().unwrap().time, 4.0);
    }

    #[test]
    fn a_stream_error_pauses_and_reports_the_error() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);
        engine.seek(1.0);
        engine.play();
        let stream_seq = streams(&script)[0].seq;
        push(&script, frame_result(stream_seq, 1.0, 7));
        assert_eq!(tag(&engine.tick()), Some(7));

        push(&script, error_result(stream_seq, 1.0, "playback failed"));
        let update = engine.tick();

        assert!(!update.playing);
        assert_eq!(update.state, PreviewState::Error("playback failed".into()));
        assert_eq!(engine.current_frame().map(|frame| frame.bgra[0]), Some(7));
        assert!(stop_count(&script) >= 1);
    }

    #[test]
    fn playing_from_the_out_point_restarts_at_in() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.set_range(1.0, 3.0);
        engine.seek(3.0);

        engine.play();

        assert_eq!(streams(&script)[0].start, 1.0);
    }

    #[test]
    fn play_before_a_range_is_known_does_nothing() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");

        engine.play();

        assert!(!engine.is_playing());
        assert!(streams(&script).is_empty());
    }

    #[test]
    fn loop_playback_restarts_at_in_at_out() {
        let (mut engine, script, now) = engine();
        engine.load("match.mp4");
        engine.set_range(1.0, 3.0);
        engine.set_looping(true);
        engine.seek(1.0);
        engine.play();
        assert_eq!(streams(&script).len(), 1);

        *now.lock().unwrap() = Duration::from_secs(3);
        let update = engine.tick();

        assert!(update.playing);
        approx(update.position, 1.0);
        assert_eq!(streams(&script).len(), 2);
        assert_eq!(streams(&script)[1].start, 1.0);
    }

    #[test]
    fn stop_returns_to_the_range_start() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.set_range(1.0, 5.0);
        engine.seek(3.0);
        engine.play();

        engine.stop();

        assert!(!engine.is_playing());
        let requests = requests(&script);
        let still = requests.last().unwrap();
        approx(still.time, 1.0);
    }

    #[test]
    fn crop_edit_during_playback_pauses_and_next_play_uses_the_new_crop() {
        let (mut engine, script, _now) = engine();
        let crop_a = CropRect {
            x: 0.0,
            y: 0.0,
            w: 640.0,
            h: 360.0,
        };
        let crop_b = CropRect {
            x: 10.0,
            y: 0.0,
            w: 320.0,
            h: 180.0,
        };
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);
        engine.set_crop(crop_a);
        engine.seek(2.0);
        engine.play();
        assert_eq!(streams(&script)[0].crop, Some(crop_a));

        engine.set_crop(crop_b);

        assert!(!engine.is_playing());
        engine.play();
        assert_eq!(streams(&script).last().unwrap().crop, Some(crop_b));
    }

    #[test]
    fn range_edit_before_the_playhead_clamps_and_restarts_at_in() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);
        engine.seek(2.0);
        engine.play();

        engine.set_range(5.0, 10.0);

        assert!(engine.is_playing());
        let streams = streams(&script);
        assert_eq!(streams.last().unwrap().start, 5.0);
        approx(engine.tick().position, 5.0);
    }

    #[test]
    fn range_edit_before_the_playhead_pauses_at_out() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);
        engine.seek(5.0);
        engine.play();

        engine.set_range(0.0, 4.0);

        assert!(!engine.is_playing());
        let update = engine.tick();
        approx(update.position, 4.0);
        let requests = requests(&script);
        approx(requests.last().unwrap().time, 3.9);
    }

    #[test]
    fn changing_the_range_clears_the_frame_cache() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.seek(1.0);
        push(&script, frame_result(2, 1.0, 1));
        assert_eq!(tag(&engine.tick()), Some(1));

        engine.set_range(0.0, 5.0);
        engine.seek(1.0);

        assert_eq!(requests(&script).len(), 3);
    }

    #[test]
    fn loading_a_new_source_stops_the_pipeline_and_clears_the_frame() {
        let (mut engine, script, _now) = engine();
        engine.load("first.mp4");
        engine.set_range(0.0, 10.0);
        engine.play();
        let stops_before = stop_count(&script);

        engine.load("second.mp4");

        assert!(!engine.is_playing());
        assert!(stop_count(&script) > stops_before);
        assert!(engine.current_frame().is_none());
        assert_eq!(engine.state(), &PreviewState::Loading);
        assert_eq!(requests(&script).last().unwrap().path, "second.mp4");
    }

    #[test]
    fn playback_quality_is_carried_into_stream_requests() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);
        engine.seek(2.0);
        engine.set_preview_quality(PreviewQuality::Fast);
        engine.play();

        assert_eq!(
            streams(&script).last().unwrap().quality,
            PreviewQuality::Fast
        );
    }

    #[test]
    fn changing_quality_while_playing_restarts_the_stream() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);
        engine.play();
        assert_eq!(streams(&script).len(), 1);

        engine.set_preview_quality(PreviewQuality::Fast);

        assert!(engine.is_playing());
        assert_eq!(streams(&script).len(), 2);
        assert_eq!(
            streams(&script).last().unwrap().quality,
            PreviewQuality::Fast
        );
    }

    #[test]
    fn pull_frame_forces_a_full_quality_still_while_scrubbing() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.set_scrubbing(true);
        engine.seek(2.0);
        assert_eq!(
            requests(&script).last().unwrap().quality,
            PreviewQuality::Fast
        );

        engine.refresh();

        assert_eq!(
            requests(&script).last().unwrap().quality,
            PreviewQuality::Full
        );
    }

    #[test]
    fn changing_profile_identity_clears_the_frame_cache() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.set_profile(profile(1920, 1080, "h264", "identity-a"));
        engine.seek(1.0);
        push(&script, frame_result(2, 1.0, 1));
        assert_eq!(tag(&engine.tick()), Some(1));

        engine.set_profile(profile(1920, 1080, "h264", "identity-b"));
        engine.set_profile(profile(1920, 1080, "h264", "identity-a"));
        engine.seek(1.0);

        assert_eq!(requests(&script).len(), 3);
    }

    // ---- scrubbing cache -----------------------------------------------

    #[test]
    fn repeated_seek_reuses_the_cached_frame() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.seek(2.0);
        push(&script, frame_result(2, 2.0, 5));
        assert_eq!(tag(&engine.tick()), Some(5));
        assert_eq!(requests(&script).len(), 2);

        engine.seek(2.04);

        assert_eq!(requests(&script).len(), 2);
        let update = engine.tick();
        assert_eq!(tag(&update), Some(5));
        approx(update.position, 2.04);
    }

    #[test]
    fn fast_scrub_frames_do_not_replace_full_quality_cache_entries() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.seek(2.0);
        push(&script, frame_result(2, 2.0, 5));
        assert_eq!(tag(&engine.tick()), Some(5));

        engine.set_scrubbing(true);
        engine.seek(2.0);
        assert_eq!(
            requests(&script).last().unwrap().quality,
            PreviewQuality::Fast
        );
        push(&script, frame_result(3, 2.0, 9));
        assert_eq!(tag(&engine.tick()), Some(9));

        engine.set_scrubbing(false);
        engine.seek(2.0);

        assert_eq!(requests(&script).len(), 3);
        let update = engine.tick();
        assert_eq!(tag(&update), Some(5));
    }

    #[test]
    fn cache_evicts_the_least_recently_used_frame() {
        // A 1x1 BGRA frame is four bytes, so a four-byte cache holds one.
        let (mut engine, script, _now) = engine_with_budget(4);
        engine.load("match.mp4");

        engine.seek(1.0);
        push(&script, frame_result(2, 1.0, 1));
        assert_eq!(tag(&engine.tick()), Some(1));
        engine.seek(1.0);
        assert_eq!(requests(&script).len(), 2);
        assert_eq!(tag(&engine.tick()), Some(1));

        engine.seek(2.0);
        assert_eq!(requests(&script).len(), 3);
        push(&script, frame_result(3, 2.0, 2));
        assert_eq!(tag(&engine.tick()), Some(2));

        engine.seek(1.0);
        assert_eq!(requests(&script).len(), 4);
        push(&script, frame_result(4, 1.0, 3));
        assert_eq!(tag(&engine.tick()), Some(3));
    }

    #[test]
    fn changing_crop_and_returning_to_the_old_crop_clears_the_cache() {
        let (mut engine, script, _now) = engine();
        let crop_a = CropRect {
            x: 0.0,
            y: 0.0,
            w: 640.0,
            h: 360.0,
        };
        let crop_b = CropRect {
            x: 10.0,
            y: 0.0,
            w: 640.0,
            h: 360.0,
        };
        engine.load("match.mp4");
        engine.set_crop(crop_a);
        engine.seek(1.0);
        push(&script, frame_result(2, 1.0, 1));
        assert_eq!(tag(&engine.tick()), Some(1));

        engine.set_crop(crop_b);
        engine.set_crop(crop_a);
        engine.seek(1.0);

        assert_eq!(requests(&script).len(), 3);
    }

    #[test]
    fn reloading_the_same_source_clears_the_cache() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.seek(1.0);
        push(&script, frame_result(2, 1.0, 1));
        assert_eq!(tag(&engine.tick()), Some(1));

        engine.load("match.mp4");
        engine.seek(1.0);

        assert_eq!(requests(&script).len(), 4);
    }

    #[test]
    fn changing_preview_quality_clears_the_cache() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.seek(1.0);
        push(&script, frame_result(2, 1.0, 1));
        assert_eq!(tag(&engine.tick()), Some(1));

        engine.set_preview_quality(PreviewQuality::Fast);
        engine.set_preview_quality(PreviewQuality::Full);
        engine.seek(1.0);

        assert_eq!(requests(&script).len(), 3);
    }

    #[test]
    fn scrubbing_requests_fast_frames_and_release_requests_full_frames() {
        let (mut engine, script, _now) = engine();
        engine.load("match.mp4");
        engine.set_scrubbing(true);
        engine.seek(2.0);
        assert_eq!(
            requests(&script).last().unwrap().quality,
            PreviewQuality::Fast
        );

        engine.set_scrubbing(false);
        engine.seek(2.0);
        assert_eq!(
            requests(&script).last().unwrap().quality,
            PreviewQuality::Full
        );
    }

    // ---- audio ---------------------------------------------------------

    #[test]
    fn audio_position_drives_the_playhead_and_selects_its_frame() {
        let (mut engine, script, audio, now) = engine_with_audio(AudioStatus::Playing);
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);
        engine.seek(2.0);
        engine.play();
        let stream_seq = streams(&script)[0].seq;
        assert_eq!(audio.lock().unwrap().starts.last().unwrap().start, 2.0);

        set_audio_position(&audio, 3.02);
        *now.lock().unwrap() = Duration::from_secs(1);
        push(&script, frame_result(stream_seq, 2.9, 1));
        push(&script, frame_result(stream_seq, 3.0, 2));
        push(&script, frame_result(stream_seq, 3.02, 3));
        let update = engine.tick();

        approx(update.position, 3.02);
        assert_eq!(tag(&update), Some(3));
        assert_eq!(streams(&script).len(), 1);
        assert_eq!(update.audio, AudioStatus::Playing);
    }

    #[test]
    fn large_audio_drift_hard_resyncs_the_video_stream() {
        let (mut engine, script, audio, now) = engine_with_audio(AudioStatus::Playing);
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);
        engine.seek(2.0);
        engine.play();

        set_audio_position(&audio, 5.0);
        *now.lock().unwrap() = Duration::from_secs(1);
        let stops_before = stop_count(&script);
        let update = engine.tick();

        approx(update.position, 5.0);
        assert_eq!(streams(&script).len(), 2);
        assert_eq!(streams(&script)[1].start, 5.0);
        assert!(stop_count(&script) > stops_before);
        assert!(update.playing);
    }

    #[test]
    fn pause_stops_audio_and_resume_starts_at_the_paused_position() {
        let (mut engine, script, audio, now) = engine_with_audio(AudioStatus::Playing);
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);
        engine.seek(2.0);
        engine.play();

        set_audio_position(&audio, 2.6);
        *now.lock().unwrap() = Duration::from_millis(100);
        approx(engine.tick().position, 2.6);

        let stops_before = audio.lock().unwrap().stops;
        engine.pause();
        assert!(!engine.is_playing());
        assert_eq!(audio.lock().unwrap().stops, stops_before + 1);

        engine.play();
        assert_eq!(audio.lock().unwrap().starts.last().unwrap().start, 2.6);
        assert_eq!(streams(&script).last().unwrap().start, 2.6);
    }

    #[test]
    fn mute_and_volume_reach_the_sink_without_stopping_the_clock() {
        let (mut engine, _script, audio, now) = engine_with_audio(AudioStatus::Playing);
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);
        engine.seek(2.0);
        engine.play();
        let stops_before = audio.lock().unwrap().stops;

        engine.set_muted(true);
        engine.set_volume(0.3);
        set_audio_position(&audio, 2.2);
        *now.lock().unwrap() = Duration::from_millis(200);
        let update = engine.tick();

        approx(update.position, 2.2);
        assert!(update.playing);
        assert_eq!(audio.lock().unwrap().muted.last(), Some(&true));
        assert_eq!(audio.lock().unwrap().volumes.last(), Some(&0.3));
        assert_eq!(audio.lock().unwrap().stops, stops_before);
    }

    #[test]
    fn unavailable_audio_falls_back_to_the_wall_clock() {
        let status = AudioStatus::Unavailable("No audio device".into());
        let (mut engine, _script, audio, now) = engine_with_audio(status.clone());
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);
        engine.seek(2.0);
        engine.play();

        *now.lock().unwrap() = Duration::from_secs(1);
        let update = engine.tick();

        approx(update.position, 3.0);
        assert!(update.playing);
        assert_eq!(update.audio, status);
        assert_eq!(audio.lock().unwrap().starts.len(), 1);
    }

    #[test]
    fn starting_audio_holds_the_picture_until_prebuffered() {
        let (mut engine, _script, audio, now) = engine_with_audio(AudioStatus::Starting);
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);
        engine.seek(2.0);
        engine.play();

        *now.lock().unwrap() = Duration::from_millis(500);
        approx(engine.tick().position, 2.0);

        set_audio_status(&audio, AudioStatus::Playing);
        set_audio_position(&audio, 2.0);
        *now.lock().unwrap() = Duration::from_secs(1);
        approx(engine.tick().position, 2.0);

        set_audio_position(&audio, 2.5);
        *now.lock().unwrap() = Duration::from_millis(1500);
        approx(engine.tick().position, 2.5);
    }

    #[test]
    fn audio_failure_mid_playback_pauses_and_keeps_the_frame() {
        let (mut engine, script, audio, now) = engine_with_audio(AudioStatus::Playing);
        engine.load("match.mp4");
        engine.set_range(0.0, 10.0);
        engine.seek(2.0);
        engine.play();
        let stream_seq = streams(&script)[0].seq;

        set_audio_position(&audio, 2.3);
        *now.lock().unwrap() = Duration::from_millis(300);
        push(&script, frame_result(stream_seq, 2.3, 7));
        let update = engine.tick();
        approx(update.position, 2.3);
        assert_eq!(tag(&update), Some(7));

        set_audio_status(&audio, AudioStatus::Unavailable("decoder failed".into()));
        *now.lock().unwrap() = Duration::from_millis(500);
        let update = engine.tick();
        approx(update.position, 2.5);
        assert!(!update.playing);
        assert_eq!(update.state, PreviewState::Error("decoder failed".into()));
        assert_eq!(engine.current_frame().map(|frame| frame.bgra[0]), Some(7));
        assert_eq!(
            update.audio,
            AudioStatus::Unavailable("decoder failed".into())
        );
    }

    // ---- proxy preview -------------------------------------------------

    #[test]
    fn proxy_decision_uses_source_capabilities() {
        let (mut engine, _script, _proxy, _now) = engine_with_proxy();
        engine.load("match.mp4");
        engine.set_profile(profile(1920, 1080, "h264", "1080p"));
        assert_eq!(engine.tick().proxy, ProxyStatus::NotNeeded);

        engine.set_profile(profile(5120, 2880, "hevc", "5k"));
        assert_eq!(engine.tick().proxy, ProxyStatus::Required);
    }

    #[test]
    fn proxy_key_is_stable_and_changes_with_range_crop_and_source() {
        let (mut engine, _script, proxy, _now) = engine_with_proxy();
        engine.load("match.mp4");
        engine.set_profile(profile(5120, 2880, "hevc", "source-a"));
        engine.set_range(1.0, 3.0);
        engine.set_crop(CropRect {
            x: 0.0,
            y: 0.0,
            w: 640.0,
            h: 360.0,
        });
        engine.play();
        let key1 = engine.proxy_key().cloned().unwrap();
        assert_eq!(proxy.lock().unwrap().starts.len(), 1);

        engine.stop();
        engine.play();
        assert_eq!(engine.proxy_key(), Some(&key1));
        assert_eq!(proxy.lock().unwrap().starts.len(), 1);

        engine.set_range(2.0, 4.0);
        engine.play();
        let key2 = engine.proxy_key().cloned().unwrap();
        assert_ne!(key1, key2);

        engine.set_crop(CropRect {
            x: 10.0,
            y: 0.0,
            w: 640.0,
            h: 360.0,
        });
        engine.play();
        let key3 = engine.proxy_key().cloned().unwrap();
        assert_ne!(key2, key3);

        engine.set_profile(profile(5120, 2880, "hevc", "source-b"));
        engine.play();
        let key4 = engine.proxy_key().cloned().unwrap();
        assert_ne!(key3, key4);
    }

    #[test]
    fn an_existing_proxy_file_is_used_on_the_first_play() {
        let (mut engine, script, proxy, _now) = engine_with_proxy();
        ready_on_start(&proxy, "/tmp/cached-proxy.mp4");
        engine.load("match.mp4");
        engine.set_profile(profile(5120, 2880, "hevc", "5k"));
        engine.set_range(0.0, 10.0);
        engine.play();

        let streams = streams(&script);
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].path, "/tmp/cached-proxy.mp4");
        assert_eq!(streams[0].crop, None);
    }

    #[test]
    fn proxy_playback_uses_time_relative_to_the_in_point() {
        let (mut engine, script, proxy, _now) = engine_with_proxy();
        engine.load("match.mp4");
        engine.set_profile(profile(5120, 2880, "hevc", "5k"));
        engine.set_range(2.0, 6.0);
        engine.seek(2.0);
        engine.play();
        set_proxy_status(
            &proxy,
            ProxyStatus::Ready {
                path: "/tmp/proxy.mp4".into(),
            },
        );
        engine.tick();

        let first = streams(&script);
        let switched = first.last().unwrap();
        assert_eq!(switched.path, "/tmp/proxy.mp4");
        approx(switched.start, 0.0);
        approx(switched.end, 4.0);

        engine.seek(3.0);
        let after_seek = streams(&script);
        let sought = after_seek.last().unwrap();
        approx(sought.start, 1.0);
        approx(sought.end, 4.0);
    }

    #[test]
    fn proxy_audio_switches_with_the_picture() {
        let (mut engine, _script, proxy, audio, _now) = engine_with_proxy_audio();
        engine.load("match.mp4");
        engine.set_profile(profile(5120, 2880, "hevc", "5k"));
        engine.set_range(2.0, 6.0);
        engine.seek(2.0);
        engine.play();
        assert_eq!(
            audio.lock().unwrap().starts.last().unwrap().path,
            "match.mp4"
        );

        set_proxy_status(
            &proxy,
            ProxyStatus::Ready {
                path: "/tmp/proxy.mp4".into(),
            },
        );
        engine.tick();

        let starts = audio.lock().unwrap();
        let latest = starts.starts.last().unwrap();
        assert_eq!(latest.path, "/tmp/proxy.mp4");
        approx(latest.start, 0.0);
        approx(latest.end, 4.0);
    }

    #[test]
    fn proxy_progress_and_readiness_switch_playback_without_losing_position() {
        let (mut engine, script, proxy, now) = engine_with_proxy();
        engine.load("match.mp4");
        engine.set_profile(profile(5120, 2880, "hevc", "5k"));
        engine.set_range(0.0, 10.0);
        engine.seek(2.0);
        engine.play();
        assert_eq!(engine.tick().proxy, ProxyStatus::Preparing { progress: 0 });

        let first_stream = streams(&script)[0].clone();
        assert_eq!(first_stream.path, "match.mp4");

        set_proxy_status(&proxy, ProxyStatus::Preparing { progress: 42 });
        assert_eq!(engine.tick().proxy, ProxyStatus::Preparing { progress: 42 });

        *now.lock().unwrap() = Duration::from_secs(1);
        let before = engine.tick();
        assert_eq!(streams(&script).len(), 1);

        set_proxy_status(
            &proxy,
            ProxyStatus::Ready {
                path: "/tmp/proxy.mp4".into(),
            },
        );
        let update = engine.tick();

        assert_eq!(
            update.proxy,
            ProxyStatus::Ready {
                path: "/tmp/proxy.mp4".into(),
            }
        );
        assert_eq!(streams(&script).len(), 2);
        let streams = streams(&script);
        let switched = streams.last().unwrap();
        assert_eq!(switched.path, "/tmp/proxy.mp4");
        assert_eq!(switched.crop, None);
        approx(switched.start, before.position);
        assert!(update.playing);
    }

    #[test]
    fn proxy_failure_falls_back_to_direct_playback() {
        let (mut engine, script, proxy, _now) = engine_with_proxy();
        engine.load("match.mp4");
        engine.set_profile(profile(5120, 2880, "hevc", "5k"));
        engine.set_range(0.0, 10.0);
        engine.play();

        set_proxy_status(&proxy, ProxyStatus::Failed("build broke".into()));
        let update = engine.tick();

        assert_eq!(update.proxy, ProxyStatus::Failed("build broke".into()));
        assert!(update.playing);
        assert_eq!(streams(&script).last().unwrap().path, "match.mp4");
    }

    #[test]
    fn cancelling_a_build_keeps_direct_playback() {
        let (mut engine, _script, proxy, _now) = engine_with_proxy();
        engine.load("match.mp4");
        engine.set_profile(profile(5120, 2880, "hevc", "5k"));
        engine.set_range(0.0, 10.0);
        engine.play();

        let cancels_before = proxy.lock().unwrap().cancels;
        engine.cancel_proxy();
        let update = engine.tick();

        assert_eq!(proxy.lock().unwrap().cancels, cancels_before + 1);
        assert_eq!(update.proxy, ProxyStatus::Cancelled);
        assert!(update.playing);
    }

    #[test]
    fn changing_the_range_invalidates_a_ready_proxy() {
        let (mut engine, script, proxy, _now) = engine_with_proxy();
        engine.load("match.mp4");
        engine.set_profile(profile(5120, 2880, "hevc", "5k"));
        engine.set_range(0.0, 10.0);
        engine.play();
        set_proxy_status(
            &proxy,
            ProxyStatus::Ready {
                path: "/tmp/proxy.mp4".into(),
            },
        );
        engine.tick();
        assert_eq!(streams(&script).last().unwrap().path, "/tmp/proxy.mp4");

        engine.set_range(1.0, 8.0);

        let update = engine.tick();
        assert!(matches!(update.proxy, ProxyStatus::Preparing { .. }));
        assert_eq!(streams(&script).last().unwrap().path, "match.mp4");
    }
}
