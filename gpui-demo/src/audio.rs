use std::collections::VecDeque;
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};

use crate::preview::{AudioRequest, AudioSink, AudioStatus};

const READ_CHUNK_BYTES: usize = 4096;
const PREBUFFER_MS: u32 = 100;
const MAX_BUFFER_SECONDS: usize = 5;

struct Shared {
    samples: VecDeque<f32>,
    start: f32,
    status: AudioStatus,
    frames_out: u64,
    volume: f32,
    muted: bool,
    playing: bool,
    sample_rate: u32,
    channels: usize,
    session: u64,
}

struct Session {
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
}

/// System-output audio adapter: ffmpeg decodes PCM into a bounded ring and the
/// cpal callback drains it. The callback always runs, emitting silence until a
/// session is playing.
pub(crate) struct CpalAudioSink {
    shared: Arc<Mutex<Shared>>,
    /// Kept alive for as long as the sink exists; cpal stops the stream when
    /// it is dropped.
    _stream: Option<Stream>,
    session: Option<Session>,
    device_error: Option<String>,
}

impl CpalAudioSink {
    pub(crate) fn new() -> Self {
        let shared = Arc::new(Mutex::new(Shared {
            samples: VecDeque::new(),
            start: 0.0,
            status: AudioStatus::Silent,
            frames_out: 0,
            volume: 1.0,
            muted: false,
            playing: false,
            sample_rate: 48_000,
            channels: 2,
            session: 0,
        }));
        match build_output(shared.clone()) {
            Ok((stream, sample_rate, channels)) => {
                {
                    let mut state = shared.lock().unwrap();
                    state.sample_rate = sample_rate;
                    state.channels = channels;
                }
                if let Err(error) = stream.play() {
                    let message = format!("Could not start audio output: {error}");
                    shared.lock().unwrap().status = AudioStatus::Unavailable(message.clone());
                    return Self {
                        shared,
                        _stream: None,
                        session: None,
                        device_error: Some(message),
                    };
                }
                Self {
                    shared,
                    _stream: Some(stream),
                    session: None,
                    device_error: None,
                }
            }
            Err(error) => {
                shared.lock().unwrap().status = AudioStatus::Unavailable(error.clone());
                Self {
                    shared,
                    _stream: None,
                    session: None,
                    device_error: Some(error),
                }
            }
        }
    }

    fn stop_session(&mut self) {
        if let Some(session) = self.session.take() {
            session.stop.store(true, Ordering::SeqCst);
            if let Ok(mut slot) = session.child.lock() {
                if let Some(child) = slot.as_mut() {
                    let _ = child.kill();
                }
            }
        }
    }
}

impl AudioSink for CpalAudioSink {
    fn start(&mut self, request: AudioRequest) {
        self.stop_session();
        if let Some(error) = &self.device_error {
            let mut state = self.shared.lock().unwrap();
            state.status = AudioStatus::Unavailable(error.clone());
            state.playing = false;
            state.samples.clear();
            return;
        }
        let (sample_rate, session_id) = {
            let mut state = self.shared.lock().unwrap();
            state.samples.clear();
            state.start = request.start;
            state.frames_out = 0;
            state.playing = true;
            state.status = AudioStatus::Starting;
            state.session = state.session.wrapping_add(1);
            (state.sample_rate, state.session)
        };
        let stop = Arc::new(AtomicBool::new(false));
        let child = Arc::new(Mutex::new(None));
        let shared = self.shared.clone();
        let thread_stop = stop.clone();
        let thread_child = child.clone();
        thread::spawn(move || {
            run_decoder(
                request,
                sample_rate,
                session_id,
                shared,
                thread_stop,
                thread_child,
            )
        });
        self.session = Some(Session { stop, child });
    }

    fn stop(&mut self) {
        self.stop_session();
        let mut state = self.shared.lock().unwrap();
        state.playing = false;
        state.samples.clear();
        state.frames_out = 0;
        state.session = state.session.wrapping_add(1);
        if !matches!(state.status, AudioStatus::Unavailable(_)) {
            state.status = AudioStatus::Silent;
        }
    }

    fn position(&self) -> Option<f32> {
        let state = self.shared.lock().unwrap();
        if state.status != AudioStatus::Playing {
            return None;
        }
        Some(state.start + state.frames_out as f32 / state.sample_rate as f32)
    }

    fn set_muted(&mut self, muted: bool) {
        self.shared.lock().unwrap().muted = muted;
    }

    fn set_volume(&mut self, volume: f32) {
        self.shared.lock().unwrap().volume = volume.clamp(0.0, 1.0);
    }

    fn status(&self) -> AudioStatus {
        self.shared.lock().unwrap().status.clone()
    }
}

impl Drop for CpalAudioSink {
    fn drop(&mut self) {
        self.stop_session();
        let mut state = self.shared.lock().unwrap();
        state.playing = false;
        state.samples.clear();
    }
}

fn run_decoder(
    request: AudioRequest,
    sample_rate: u32,
    session_id: u64,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    child_slot: Arc<Mutex<Option<Child>>>,
) {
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
            "-vn",
            "-ac",
            "2",
            "-ar",
            &sample_rate.to_string(),
            "-f",
            "f32le",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            set_unavailable(
                &shared,
                session_id,
                format!("Could not start audio decoder: {error}"),
            );
            return;
        }
    };
    let Some(stdout) = child.stdout.take() else {
        set_unavailable(
            &shared,
            session_id,
            "Audio decoder returned no output".into(),
        );
        return;
    };
    if let Ok(mut slot) = child_slot.lock() {
        *slot = Some(child);
    }

    let mut reader = stdout;
    let mut bytes = [0u8; READ_CHUNK_BYTES];
    let mut carry: Vec<u8> = Vec::new();
    let mut total_samples = 0usize;
    let prebuffer_samples = (sample_rate as usize / 1000 * PREBUFFER_MS as usize) * 2;
    let max_samples = sample_rate as usize * 2 * MAX_BUFFER_SECONDS;

    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }

        // Push as much of the carry as the ring can take before reading more.
        // When the ring is full, stop reading so ffmpeg blocks on the pipe
        // instead of dropping audio.
        let mut state = shared.lock().unwrap();
        if state.session != session_id {
            break;
        }
        let capacity = max_samples.saturating_sub(state.samples.len());
        let complete = carry.len() / 4 * 4;
        let to_push = complete.min(capacity * 4);
        let mut consumed = 0;
        while consumed < to_push {
            let sample = f32::from_le_bytes([
                carry[consumed],
                carry[consumed + 1],
                carry[consumed + 2],
                carry[consumed + 3],
            ]);
            state.samples.push_back(sample);
            consumed += 4;
        }
        total_samples += consumed / 4;
        if state.status == AudioStatus::Starting && state.samples.len() >= prebuffer_samples {
            state.status = AudioStatus::Playing;
        }
        let buffer_full = state.samples.len() >= max_samples;
        drop(state);

        if consumed > 0 {
            carry.drain(..consumed);
        }
        if buffer_full {
            thread::sleep(Duration::from_millis(5));
            continue;
        }
        if carry.len() >= 4 {
            continue;
        }

        let read = match reader.read(&mut bytes) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) => {
                if !stop.load(Ordering::SeqCst) {
                    set_unavailable(&shared, session_id, format!("Audio decode failed: {error}"));
                }
                break;
            }
        };
        carry.extend_from_slice(&bytes[..read]);
    }

    if stop.load(Ordering::SeqCst) {
        return;
    }
    let mut state = shared.lock().unwrap();
    if state.session != session_id {
        return;
    }
    if total_samples == 0 {
        state.status = AudioStatus::Unavailable("No audio in this source".into());
        state.playing = false;
    } else if state.status == AudioStatus::Starting {
        state.status = AudioStatus::Playing;
    }
}

fn set_unavailable(shared: &Arc<Mutex<Shared>>, session_id: u64, message: String) {
    let mut state = shared.lock().unwrap();
    if state.session != session_id {
        return;
    }
    state.status = AudioStatus::Unavailable(message);
    state.playing = false;
    state.samples.clear();
}

fn build_output(shared: Arc<Mutex<Shared>>) -> Result<(Stream, u32, usize), String> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "No audio device".to_string())?;
    let supported = device
        .default_output_config()
        .map_err(|error| format!("Could not read audio device config: {error}"))?;
    let sample_rate = supported.sample_rate().0;
    let channels = supported.channels() as usize;
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.config();
    let shared_f32 = shared.clone();
    let stream = match sample_format {
        SampleFormat::F32 => device
            .build_output_stream(
                &config,
                move |data: &mut [f32], _| fill_f32(&shared_f32, data),
                stream_error(shared.clone()),
                None,
            )
            .map_err(|error| format!("Could not open audio output: {error}"))?,
        SampleFormat::F64 => device
            .build_output_stream(
                &config,
                move |data: &mut [f64], _| fill_f64(&shared_f32, data),
                stream_error(shared.clone()),
                None,
            )
            .map_err(|error| format!("Could not open audio output: {error}"))?,
        SampleFormat::I16 => device
            .build_output_stream(
                &config,
                move |data: &mut [i16], _| fill_i16(&shared_f32, data),
                stream_error(shared.clone()),
                None,
            )
            .map_err(|error| format!("Could not open audio output: {error}"))?,
        SampleFormat::U16 => device
            .build_output_stream(
                &config,
                move |data: &mut [u16], _| fill_u16(&shared_f32, data),
                stream_error(shared.clone()),
                None,
            )
            .map_err(|error| format!("Could not open audio output: {error}"))?,
        other => return Err(format!("Unsupported audio sample format: {other:?}")),
    };
    Ok((stream, sample_rate, channels))
}

fn stream_error(shared: Arc<Mutex<Shared>>) -> impl FnMut(cpal::StreamError) + Send + 'static {
    move |error| {
        eprintln!("audio output error: {error}");
        if let Ok(mut state) = shared.lock() {
            if state.playing {
                state.status = AudioStatus::Unavailable(format!("Audio output failed: {error}"));
                state.playing = false;
            }
        }
    }
}

fn fill_f32(shared: &Arc<Mutex<Shared>>, data: &mut [f32]) {
    let mut state = shared.lock().unwrap();
    if !state.playing || state.status != AudioStatus::Playing {
        data.fill(0.0);
        return;
    }
    let gain = if state.muted { 0.0 } else { state.volume };
    let channels = state.channels.max(1);
    for frame in data.chunks_mut(channels) {
        let left = state.samples.pop_front().unwrap_or(0.0);
        let right = state.samples.pop_front().unwrap_or(0.0);
        for (index, sample) in frame.iter_mut().enumerate() {
            *sample = match channels {
                1 => (left + right) * 0.5,
                _ if index == 0 => left,
                _ if index == 1 => right,
                _ => 0.0,
            } * gain;
        }
        state.frames_out += 1;
    }
}

fn fill_f64(shared: &Arc<Mutex<Shared>>, data: &mut [f64]) {
    let mut buffer = vec![0.0f32; data.len()];
    fill_f32(shared, &mut buffer);
    for (out, sample) in data.iter_mut().zip(buffer) {
        *out = sample as f64;
    }
}

fn fill_i16(shared: &Arc<Mutex<Shared>>, data: &mut [i16]) {
    let mut buffer = vec![0.0f32; data.len()];
    fill_f32(shared, &mut buffer);
    for (out, sample) in data.iter_mut().zip(buffer) {
        *out = (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
    }
}

fn fill_u16(shared: &Arc<Mutex<Shared>>, data: &mut [u16]) {
    let mut buffer = vec![0.0f32; data.len()];
    fill_f32(shared, &mut buffer);
    for (out, sample) in data.iter_mut().zip(buffer) {
        *out = ((sample.clamp(-1.0, 1.0) * 0.5 + 0.5) * u16::MAX as f32) as u16;
    }
}
